//! The copies of a texture that uploads write while frames sample it (`usage::APPEND_ONLY`, on
//! Android). A GLES driver asked to write a texture that a frame in flight samples copies all of it
//! first (Mali's do): 4 MiB or more of glyph curves, on every frame that adds a glyph. So such a
//! texture has three GL textures. Frames sample the current one, which has every upload; the first
//! upload after a frame drew it goes to the next one, which first takes the uploads it missed. The
//! copy changes at most once per frame that draws the texture, so the one an upload writes wasn't
//! drawn by the last two frames that drew the texture.

use super::sys::GLuint;
use std::cell::Cell;
use std::sync::Arc;

/// How many GL textures a ring keeps.
pub(super) const COPIES: usize = 3;

pub(super) struct Ring {
    copies: Vec<TexCopy>,
    /// the copy frames sample (`GlTex::name`)
    current: usize,
    /// a frame drew the current copy since its last upload (`GlTex::sampled`)
    drawn: Cell<bool>,
    /// the most a copy's missed uploads add up to, in bytes: twice the texture
    limit: usize,
}

struct TexCopy {
    name: GLuint,
    /// the uploads it missed while another copy was current, oldest first: (rect, its rows)
    missed: Vec<([u32; 4], Arc<Vec<u8>>)>,
}

impl Ring {
    /// `bytes`: what one copy holds.
    pub fn new(names: &[GLuint], bytes: u64) -> Self {
        let copies = names.iter().map(|&name| TexCopy { name, missed: Vec::new() }).collect();
        Self { copies, current: 0, drawn: Cell::new(false), limit: usize::try_from(bytes.saturating_mul(2)).unwrap_or(usize::MAX) }
    }

    pub fn names(&self) -> impl Iterator<Item = GLuint> + '_ {
        self.copies.iter().map(|c| c.name)
    }

    /// A frame samples the current copy, so the next upload goes to another one.
    pub fn mark_drawn(&self) {
        self.drawn.set(true);
    }

    /// Writes `rect` (`bytes`: its tightly packed rows) with `write(copy, rect, bytes)`: into the
    /// current copy, or, once a frame drew that one, into the next, after the uploads that one
    /// missed. The other copies get it later. Returns the copy frames sample from now on.
    pub fn upload(&mut self, rect: [u32; 4], bytes: Vec<u8>, mut write: impl FnMut(GLuint, [u32; 4], &[u8])) -> GLuint {
        if self.drawn.replace(false) {
            self.current = (self.current + 1) % self.copies.len();
            catch_up(&mut self.copies[self.current], &mut write);
        }
        let current = self.current;
        write(self.copies[current].name, rect, &bytes);
        let bytes = Arc::new(bytes);
        for (i, copy) in self.copies.iter_mut().enumerate() {
            if i == current { continue; }
            // an upload replaces the ones it covers
            copy.missed.retain(|(missed, _)| !covers(rect, *missed));
            copy.missed.push((rect, bytes.clone()));
            // past the limit (many uploads with no frame between them) the copy takes them now
            if copy.missed.iter().map(|(_, b)| b.len()).sum::<usize>() > self.limit {
                catch_up(copy, &mut write);
            }
        }
        self.copies[current].name
    }
}

fn catch_up(copy: &mut TexCopy, write: &mut impl FnMut(GLuint, [u32; 4], &[u8])) {
    for (rect, bytes) in copy.missed.drain(..) {
        write(copy.name, rect, &bytes);
    }
}

/// Whether rect `a` holds all of `b`.
fn covers(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] <= b[0] && a[1] <= b[1] && a[0] + a[2] >= b[0] + b[2] && a[1] + a[3] >= b[1] + b[3]
}
