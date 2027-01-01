//! Which GPU API a desktop Linux window renders with, in a build that carries
//! both (the `vulkan` feature or `MAKEPAD=vulkan`). The default is decided at
//! startup: try Vulkan, and render with OpenGL ES when no usable hardware
//! device answers (no driver installed, only a software rasterizer such as
//! lavapipe, or an X11 session), so one binary works everywhere without
//! configuration. `MAKEPAD_GPU` overrides it: `gl` renders with OpenGL ES
//! without probing Vulkan; `vulkan` insists on Vulkan (any device, panicking
//! when it is unusable); `auto` is the default.
//!
//! On X11, a driver without OpenGL ES 3.0 gets desktop OpenGL through GLX
//! instead (see `x11/opengl_glx.rs`). `glx` asks for that on any driver, and
//! means `gl` on Wayland and in hosted apps.
//!
//! Windowed and hosted (`--stdin-loop`) apps consult this. A host that renders
//! with OpenGL can't show the frames of a Vulkan app, so it has to start its
//! apps with `gl`. The direct (DRM/KMS) renderer of such a build is
//! Vulkan-only, and an OpenGL-only build (`MAKEPAD=gl`, or no `vulkan`
//! feature) only looks for `glx`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GpuPreference {
    Auto,
    OpenGl,
    Glx,
    Vulkan,
}

pub(crate) fn gpu_preference() -> GpuPreference {
    match std::env::var("MAKEPAD_GPU")
        .ok()
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("") | Some("auto") => GpuPreference::Auto,
        Some("gl") | Some("opengl") | Some("gles") | Some("opengles") => GpuPreference::OpenGl,
        Some("glx") => GpuPreference::Glx,
        Some("vulkan") | Some("vk") => GpuPreference::Vulkan,
        Some(other) => {
            crate::warning!("MAKEPAD_GPU={other:?} is not one of auto, gl, glx, vulkan; using auto");
            GpuPreference::Auto
        }
    }
}
