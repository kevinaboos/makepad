//! Just enough of Apple's XML property lists to read provisioning profiles and entitlements and
//! to write entitlements. Other plist formats go through `plutil -convert xml1` first.

use crate::utils::run_command;
use std::path::Path;
use std::process::Command;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Plist {
    /// Keys in document order.
    Dict(Vec<(String, Plist)>),
    Array(Vec<Plist>),
    String(String),
    Bool(bool),
    /// Kept as written, so no value is ever out of range.
    Integer(String),
    Real(String),
    Date(String),
    Data(Vec<u8>),
}

impl Plist {
    pub(super) fn get(&self, key: &str) -> Option<&Plist> {
        match self {
            Plist::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Plist::String(s) => Some(s),
            _ => None,
        }
    }

    pub(super) fn as_array(&self) -> Option<&[Plist]> {
        match self {
            Plist::Array(items) => Some(items),
            _ => None,
        }
    }

    pub(super) fn as_dict(&self) -> Option<&[(String, Plist)]> {
        match self {
            Plist::Dict(entries) => Some(entries),
            _ => None,
        }
    }

    /// A short, readable form for messages.
    pub(super) fn describe(&self) -> String {
        match self {
            Plist::Dict(_) => "a dictionary".to_string(),
            Plist::Array(items) => {
                let items: Vec<String> = items.iter().map(Plist::describe).collect();
                format!("[{}]", items.join(", "))
            }
            Plist::String(s) => s.clone(),
            Plist::Bool(b) => b.to_string(),
            Plist::Integer(s) | Plist::Real(s) | Plist::Date(s) => s.clone(),
            Plist::Data(bytes) => format!("{} bytes of data", bytes.len()),
        }
    }

    /// The whole XML document for this value.
    pub(super) fn to_xml(&self) -> String {
        let mut out = String::from(concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n",
        ));
        self.write_xml(&mut out, 0);
        out.push_str("</plist>\n");
        out
    }

    fn write_xml(&self, out: &mut String, depth: usize) {
        let indent = "\t".repeat(depth);
        match self {
            Plist::Dict(entries) if entries.is_empty() => out.push_str(&format!("{indent}<dict/>\n")),
            Plist::Dict(entries) => {
                out.push_str(&format!("{indent}<dict>\n"));
                for (key, value) in entries {
                    out.push_str(&format!("{indent}\t<key>{}</key>\n", escape(key)));
                    value.write_xml(out, depth + 1);
                }
                out.push_str(&format!("{indent}</dict>\n"));
            }
            Plist::Array(items) if items.is_empty() => out.push_str(&format!("{indent}<array/>\n")),
            Plist::Array(items) => {
                out.push_str(&format!("{indent}<array>\n"));
                for item in items {
                    item.write_xml(out, depth + 1);
                }
                out.push_str(&format!("{indent}</array>\n"));
            }
            Plist::String(s) => out.push_str(&format!("{indent}<string>{}</string>\n", escape(s))),
            Plist::Bool(true) => out.push_str(&format!("{indent}<true/>\n")),
            Plist::Bool(false) => out.push_str(&format!("{indent}<false/>\n")),
            Plist::Integer(s) => out.push_str(&format!("{indent}<integer>{s}</integer>\n")),
            Plist::Real(s) => out.push_str(&format!("{indent}<real>{s}</real>\n")),
            Plist::Date(s) => out.push_str(&format!("{indent}<date>{s}</date>\n")),
            Plist::Data(bytes) => out.push_str(&format!(
                "{indent}<data>{}</data>\n",
                crate::makepad_network::digest::base64_encode(bytes)
            )),
        }
    }
}

/// Reads a plist file in any format plutil understands (XML, binary or JSON).
pub(super) fn read_file(path: &Path) -> Result<Plist, String> {
    let xml = run_command(
        Command::new("/usr/bin/plutil")
            .args(["-convert", "xml1", "-o", "-", "--"])
            .arg(path),
    )?;
    parse(&xml)
}

/// Parses an XML plist document.
pub(super) fn parse(xml: &str) -> Result<Plist, String> {
    let mut parser = Parser { xml, pos: 0 };
    loop {
        match parser.next_tag()? {
            Tag::Open(name) if name == "plist" => break,
            Tag::Open(name) | Tag::Empty(name) | Tag::Close(name) => {
                return Err(format!("expected <plist>, found <{name}>"))
            }
        }
    }
    let first = parser.next_tag()?;
    let value = parser.value(first)?;
    match parser.next_tag()? {
        Tag::Close(name) if name == "plist" => Ok(value),
        _ => Err("expected </plist> after the root value".to_string()),
    }
}

enum Tag {
    Open(String),
    Close(String),
    Empty(String),
}

struct Parser<'a> {
    xml: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.xml[self.pos..]
    }

    /// The next element tag, skipping text between tags, declarations and comments.
    fn next_tag(&mut self) -> Result<Tag, String> {
        loop {
            let start = self
                .rest()
                .find('<')
                .ok_or_else(|| "unexpected end of the plist".to_string())?;
            self.pos += start;
            let rest = self.rest();
            let skip_until = if rest.starts_with("<!--") {
                Some("-->")
            } else if rest.starts_with("<?") {
                Some("?>")
            } else if rest.starts_with("<!") {
                Some(">")
            } else {
                None
            };
            if let Some(end) = skip_until {
                let len = rest
                    .find(end)
                    .ok_or_else(|| "unterminated declaration in the plist".to_string())?;
                self.pos += len + end.len();
                continue;
            }
            let len = rest
                .find('>')
                .ok_or_else(|| "unterminated tag in the plist".to_string())?;
            let inner = &rest[1..len];
            self.pos += len + 1;
            if let Some(name) = inner.strip_prefix('/') {
                return Ok(Tag::Close(name.trim().to_string()));
            }
            let (inner, empty) = match inner.strip_suffix('/') {
                Some(inner) => (inner, true),
                None => (inner, false),
            };
            // Attributes (like <plist version="1.0">) don't matter here.
            let name = inner.split_whitespace().next().unwrap_or("").to_string();
            return Ok(if empty { Tag::Empty(name) } else { Tag::Open(name) });
        }
    }

    /// The unescaped text up to the closing tag `name`, which it consumes.
    fn text_until_close(&mut self, name: &str) -> Result<String, String> {
        let close = format!("</{name}>");
        let len = self
            .rest()
            .find(&close)
            .ok_or_else(|| format!("missing {close} in the plist"))?;
        let raw = &self.rest()[..len];
        if raw.contains('<') {
            return Err(format!("unexpected markup inside <{name}> in the plist"));
        }
        let text = unescape(raw)?;
        self.pos += len + close.len();
        Ok(text)
    }

    fn value(&mut self, tag: Tag) -> Result<Plist, String> {
        match tag {
            Tag::Empty(name) => match name.as_str() {
                "true" => Ok(Plist::Bool(true)),
                "false" => Ok(Plist::Bool(false)),
                "dict" => Ok(Plist::Dict(Vec::new())),
                "array" => Ok(Plist::Array(Vec::new())),
                "string" => Ok(Plist::String(String::new())),
                "data" => Ok(Plist::Data(Vec::new())),
                _ => Err(format!("unexpected <{name}/> in the plist")),
            },
            Tag::Close(name) => Err(format!("unexpected </{name}> in the plist")),
            Tag::Open(name) => match name.as_str() {
                "dict" => {
                    let mut entries = Vec::new();
                    loop {
                        match self.next_tag()? {
                            Tag::Close(name) if name == "dict" => return Ok(Plist::Dict(entries)),
                            Tag::Open(name) if name == "key" => {
                                let key = self.text_until_close("key")?;
                                let tag = self.next_tag()?;
                                entries.push((key, self.value(tag)?));
                            }
                            Tag::Empty(name) if name == "key" => {
                                let tag = self.next_tag()?;
                                entries.push((String::new(), self.value(tag)?));
                            }
                            _ => return Err("expected <key> in a plist dictionary".to_string()),
                        }
                    }
                }
                "array" => {
                    let mut items = Vec::new();
                    loop {
                        match self.next_tag()? {
                            Tag::Close(name) if name == "array" => return Ok(Plist::Array(items)),
                            tag => items.push(self.value(tag)?),
                        }
                    }
                }
                "string" => Ok(Plist::String(self.text_until_close("string")?)),
                "integer" => Ok(Plist::Integer(self.text_until_close("integer")?.trim().to_string())),
                "real" => Ok(Plist::Real(self.text_until_close("real")?.trim().to_string())),
                "date" => Ok(Plist::Date(self.text_until_close("date")?.trim().to_string())),
                "data" => {
                    let text = self.text_until_close("data")?;
                    Ok(Plist::Data(base64_decode(&text)?))
                }
                _ => Err(format!("unexpected <{name}> in the plist")),
            },
        }
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn unescape(text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let semi = rest[amp..]
            .find(';')
            .ok_or_else(|| "unterminated entity in the plist".to_string())?;
        let entity = &rest[amp + 1..amp + semi];
        let decoded = match entity {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) = entity.strip_prefix("#x") {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse().ok()
                } else {
                    None
                };
                code.and_then(char::from_u32)
                    .ok_or_else(|| format!("unknown entity &{entity}; in the plist"))?
            }
        };
        out.push(decoded);
        rest = &rest[amp + semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Standard base64 as plists write it, ignoring whitespace.
fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut bits = 0u32;
    let mut count = 0;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ if byte.is_ascii_whitespace() => continue,
            _ => return Err("invalid base64 in a plist <data>".to_string()),
        };
        bits = bits << 6 | value as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Ok(out)
}
