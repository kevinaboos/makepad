//! The app's bundle settings beyond its Info.plist: its entitlements file and its app
//! extensions (`[[package.metadata.makepad.<ios|tvos>.extensions]]`), which are other `[[bin]]`
//! targets of the app's package, bundled as `PlugIns/<name>.appex`.

use super::compile::ProvisionData;
use super::entitlements::{profile_covers_bundle, Requested};
use super::info_plist::{self, platform_key, InfoPlist, PackageMetadata};
use super::plist::Plist;
use super::{AppleOs, AppleTarget};
use crate::makepad_shell::*;
use crate::utils::is_plain_name;
use makepad_micro_serde::JsonValue;
use makepad_toml_parser::{parse_toml, Toml, TomlTable};
use std::path::{Path, PathBuf};

/// `[package.metadata.makepad.<ios|tvos>]`: how to bundle the app and its extensions.
pub(super) struct BundleConfig {
    /// The `[[bin]]` that's the app itself.
    pub(super) app_bin: String,
    pub(super) info_plist: Option<InfoPlist>,
    pub(super) entitlements: Option<Requested>,
    pub(super) extensions: Vec<Extension>,
}

/// One `[[package.metadata.makepad.<ios|tvos>.extensions]]`.
pub(super) struct Extension {
    /// The `[[bin]]` target that is the extension's executable.
    pub(super) bin: String,
    /// The bundle's name: `PlugIns/<name>.appex`, and its `CFBundleName`.
    pub(super) name: String,
    /// Appended to the app's bundle id, after a dot.
    pub(super) bundle_id_suffix: String,
    pub(super) extension_point: String,
    pub(super) principal_class: String,
    pub(super) info_plist: Option<InfoPlist>,
    pub(super) entitlements: Option<Requested>,
}

impl BundleConfig {
    /// Reads the settings of `build_crate`, the package cargo builds in `cwd`.
    pub(super) fn load(cwd: &Path, build_crate: &str, os: AppleOs) -> Result<Self, String> {
        let package = PackageMetadata::read(cwd, build_crate)?;
        let info_plist = info_plist::load_from(&package, os)?;
        let prefix = format!("package.metadata.makepad.{}", platform_key(os));
        let manifest = package.manifest.display().to_string();
        let table = package.platform_table(os);

        let entitlements = match table.and_then(|table| table.key("entitlements")) {
            None => None,
            Some(value) => Some(Requested::load(path_setting(
                value,
                &format!("{prefix}.entitlements"),
                &package,
            )?)?),
        };

        let mut extensions = Vec::new();
        match table.and_then(|table| table.key("extensions")) {
            None => {}
            Some(JsonValue::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    let key = format!("{prefix}.extensions[{index}]");
                    extensions.push(Extension::parse(item, &key, &package)?);
                }
            }
            Some(_) => {
                return Err(format!(
                    "{prefix}.extensions in {manifest} must be an array of tables ([[{prefix}.extensions]])"
                ))
            }
        }

        for (index, ext) in extensions.iter().enumerate() {
            if !package.bins.contains(&ext.bin) {
                return Err(format!(
                    "{prefix}.extensions[{index}] in {manifest}: `{}` isn't a [[bin]] target of the package (it has: {})",
                    ext.bin,
                    package.bins.join(", ")
                ));
            }
            for earlier in &extensions[..index] {
                let clash = if earlier.bin == ext.bin {
                    Some(("bin", &ext.bin))
                } else if earlier.name == ext.name {
                    Some(("name", &ext.name))
                } else if earlier.bundle_id_suffix == ext.bundle_id_suffix {
                    Some(("bundle_id_suffix", &ext.bundle_id_suffix))
                } else {
                    None
                };
                if let Some((key, value)) = clash {
                    return Err(format!(
                        "{prefix}.extensions in {manifest}: two extensions have {key} = \"{value}\""
                    ));
                }
            }
        }

        // The app's binary is the package's first [[bin]] that no extension uses, else the one
        // named after the package (src/main.rs), as without extensions.
        let declared = match declared_bins(&package.manifest) {
            Ok(declared) => declared,
            Err(_) if extensions.is_empty() => Vec::new(),
            Err(e) => return Err(e),
        };
        let app_bin = declared
            .iter()
            .find(|bin| !extensions.iter().any(|ext| &ext.bin == *bin))
            .cloned()
            .unwrap_or_else(|| package.name.clone());
        if let Some(ext) = extensions.iter().find(|ext| ext.bin == app_bin) {
            return Err(format!(
                "{prefix}.extensions in {manifest}: the extension {} uses `{app_bin}`, the app's own binary. \
                 Give the extension a [[bin]] of its own.",
                ext.name
            ));
        }
        if !extensions.is_empty() && !package.bins.contains(&app_bin) {
            return Err(format!(
                "{manifest} has no binary target for the app besides its extensions' ones. \
                 The app's is the first [[bin]] that no extension uses, else src/main.rs."
            ));
        }
        // A mistyped extension `bin` naming the app's [[bin]] would otherwise swap the two.
        if let Some(position) = declared.iter().position(|bin| *bin == app_bin) {
            if let Some(ext) = extensions.iter().find(|ext| declared[..position].contains(&ext.bin)) {
                return Err(format!(
                    "{prefix}.extensions in {manifest}: the extension {} uses `{}`, which is declared before `{app_bin}`, \
                     the [[bin]] that would be the app's. Declare the app's [[bin]] first, before the extensions' ones, \
                     and check that each extension's `bin` is its own.",
                    ext.name, ext.bin
                ));
            }
        }

        Ok(Self { app_bin, info_plist, entitlements, extensions })
    }

    /// Whether this build needs more than the app's binary and the base signature.
    pub(super) fn has_extras(&self) -> bool {
        self.entitlements.is_some() || !self.extensions.is_empty()
    }
}

/// A path setting, relative to the package's directory.
fn path_setting(value: &JsonValue, key: &str, package: &PackageMetadata) -> Result<PathBuf, String> {
    match value {
        JsonValue::String(path) if !path.is_empty() => Ok(package.crate_dir.join(path)),
        _ => Err(format!(
            "{key} in {} must be a nonempty path string",
            package.manifest.display()
        )),
    }
}

/// The names of the `[[bin]]` targets that `manifest` declares, in its order
/// (Cargo metadata sorts targets by name).
fn declared_bins(manifest: &Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(manifest)
        .map_err(|e| format!("Cannot read {}: {e}", manifest.display()))?;
    let toml = parse_toml(&text).map_err(|e| format!("Cannot parse {}: {e}", manifest.display()))?;
    let tables: Vec<&TomlTable> = match toml.get_path(&["bin"]) {
        Some(Toml::ArrayOfTables(tables)) => tables.iter().collect(),
        Some(Toml::Array(items)) => items.iter().filter_map(Toml::as_table).collect(),
        _ => Vec::new(),
    };
    Ok(tables
        .iter()
        .filter_map(|table| table.get("name").and_then(Toml::as_str))
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect())
}

impl Extension {
    fn parse(value: &JsonValue, key: &str, package: &PackageMetadata) -> Result<Self, String> {
        let manifest = package.manifest.display();
        let Some(table) = value.object() else {
            return Err(format!("{key} in {manifest} must be a table"));
        };
        const KNOWN: [&str; 7] = [
            "bin",
            "name",
            "bundle_id_suffix",
            "extension_point",
            "principal_class",
            "info_plist",
            "entitlements",
        ];
        let mut keys: Vec<&String> = table.keys().collect();
        keys.sort();
        if let Some(unknown) = keys.iter().find(|name| !KNOWN.contains(&name.as_str())) {
            return Err(format!(
                "{key} in {manifest} has `{unknown}`, which this cargo-makepad doesn't support (known: {})",
                KNOWN.join(", ")
            ));
        }
        // Each one ends up in a bundle id, a plist or a path inside the bundle.
        let name = |field: &str, valid: fn(&str) -> bool, what: &str| match table.get(field) {
            Some(JsonValue::String(value)) if valid(value) => Ok(value.clone()),
            Some(_) => Err(format!("{key}.{field} in {manifest} must be {what}")),
            None => Err(format!("{key} in {manifest} needs `{field}`")),
        };
        let plain = "a name of ASCII letters, digits, `.`, `_` and `-`";
        let path = |field: &str| {
            table
                .get(field)
                .map(|value| path_setting(value, &format!("{key}.{field}"), package))
                .transpose()
        };
        Ok(Self {
            bin: name("bin", is_plain_name, plain)?,
            name: name("name", is_plain_name, plain)?,
            bundle_id_suffix: name(
                "bundle_id_suffix",
                is_bundle_id_part,
                "ASCII letters, digits, `-` and `.`, without a leading or trailing dot",
            )?,
            extension_point: name("extension_point", is_plain_name, plain)?,
            principal_class: name("principal_class", is_plain_name, plain)?,
            info_plist: path("info_plist")?.map(InfoPlist::read).transpose()?,
            entitlements: path("entitlements")?.map(Requested::load).transpose()?,
        })
    }

    pub(super) fn bundle_id(&self, app_bundle_id: &str) -> String {
        format!("{app_bundle_id}.{}", self.bundle_id_suffix)
    }

    /// `PlugIns/<name>.appex` in `app_dir`.
    pub(super) fn appex_dir(&self, app_dir: &Path) -> PathBuf {
        app_dir.join("PlugIns").join(format!("{}.appex", self.name))
    }

    /// Writes the extension's bundle into `app_dir`, with the executable built at `src_bin`.
    /// Its versions, minimum OS and device families are the app's, from `app_plist`.
    pub(super) fn bundle(
        &self,
        app_dir: &Path,
        app_bundle_id: &str,
        app_plist: &Plist,
        target: AppleTarget,
        src_bin: &Path,
    ) -> Result<PathBuf, String> {
        let (platform, platform_name) = target.platform_names();
        let string = |value: &str| Plist::String(value.to_string());
        let mut entries = vec![
            ("CFBundleDevelopmentRegion".to_string(), string("en")),
            ("CFBundleDisplayName".to_string(), string(&self.name)),
            ("CFBundleExecutable".to_string(), string(&self.bin)),
            ("CFBundleIdentifier".to_string(), string(&self.bundle_id(app_bundle_id))),
            ("CFBundleInfoDictionaryVersion".to_string(), string("6.0")),
            ("CFBundleName".to_string(), string(&self.name)),
            ("CFBundlePackageType".to_string(), string("XPC!")),
            ("CFBundleSupportedPlatforms".to_string(), Plist::Array(vec![string(platform)])),
        ];
        // The App Store wants the app's versions in its extensions, and a matching toolchain.
        for (key, value) in app_plist.as_dict().unwrap_or_default() {
            let copy = matches!(
                key.as_str(),
                "CFBundleShortVersionString" | "CFBundleVersion" | "MinimumOSVersion" | "UIDeviceFamily"
            ) || (key.starts_with("DT") && key != "DTPlatformName");
            if copy {
                entries.push((key.clone(), value.clone()));
            }
        }
        entries.push(("DTPlatformName".to_string(), string(platform_name)));
        entries.push((
            "NSExtension".to_string(),
            Plist::Dict(vec![
                ("NSExtensionPointIdentifier".to_string(), string(&self.extension_point)),
                ("NSExtensionPrincipalClass".to_string(), string(&self.principal_class)),
            ]),
        ));
        let generated = Plist::Dict(entries).to_xml();
        let plist = match &self.info_plist {
            Some(custom) => custom.merge_extension(&generated)?,
            None => generated,
        };

        let appex_dir = self.appex_dir(app_dir);
        mkdir(&appex_dir)?;
        write_text(&appex_dir.join("Info.plist"), &plist)?;
        cp(src_bin, &appex_dir.join(&self.bin), true)?;
        Ok(appex_dir)
    }
}

/// Whether `part` can follow `<app bundle id>.`: bundle ids allow ASCII letters, digits, `-` and `.`.
fn is_bundle_id_part(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('.')
        && !part.ends_with('.')
        && !part.contains("..")
        && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
}

/// Picks the installed profile to sign an extension with: one for `bundle_id` from the app
/// profile's team, of the same kind (development, ad hoc, App Store or enterprise), unexpired,
/// with the signing certificate (`cert_sha1`, if known) and the devices the app's profile lists
/// out of `devices`. A profile for exactly `bundle_id` beats a wildcard one, then the newest wins.
/// When a wildcard one wins, this also returns why each profile for exactly `bundle_id` lost.
pub(super) fn select_profile<'a>(
    profiles: &'a [ProvisionData],
    app_profile: &ProvisionData,
    bundle_id: &str,
    cert_sha1: Option<&str>,
    devices: &[&str],
    now: &str,
) -> Result<(&'a ProvisionData, Vec<String>), String> {
    let team = &app_profile.team_ident;
    let exact = format!("{team}.{bundle_id}");
    let kind = |profile: &ProvisionData| {
        (
            profile.provisions_all_devices,
            profile.devices.is_empty(),
            profile.entitlements.get("get-task-allow") == Some(&Plist::Bool(true)),
        )
    };
    let mut candidates = Vec::new();
    let mut rejected = Vec::new();
    for profile in profiles {
        if &profile.team_ident != team || !profile_covers_bundle(profile, bundle_id) {
            continue;
        }
        let missing_devices: Vec<&str> = devices
            .iter()
            .copied()
            .filter(|device| app_profile.devices.iter().any(|d| d == device))
            .filter(|device| !profile.devices.iter().any(|d| d == device))
            .collect();
        let problem = if profile.expiration_date.as_str() <= now {
            Some(format!("expired on {}", profile.expiration_date))
        } else if kind(profile) != kind(app_profile) {
            Some("a different kind of profile than the app's (development, ad hoc, App Store or enterprise)".to_string())
        } else if cert_sha1.is_some_and(|cert| {
            !profile.certificates.iter().any(|c| c.eq_ignore_ascii_case(cert))
        }) {
            Some("doesn't include the signing certificate".to_string())
        } else if !profile.provisions_all_devices && !missing_devices.is_empty() {
            Some(format!("doesn't include the device {}", missing_devices.join(", ")))
        } else {
            None
        };
        match problem {
            None => candidates.push(profile),
            Some(problem) => rejected.push((
                profile.app_identifier == exact,
                format!("  - \"{}\" ({}): {problem}", profile.name, profile.uuid),
            )),
        }
    }
    candidates.sort_by(|a, b| {
        let exact_first = (b.app_identifier == exact).cmp(&(a.app_identifier == exact));
        exact_first.then_with(|| b.creation_date.cmp(&a.creation_date))
    });
    if let Some(profile) = candidates.first() {
        let passed_over = if profile.app_identifier == exact {
            Vec::new()
        } else {
            rejected.into_iter().filter(|(exact, _)| *exact).map(|(_, line)| line).collect()
        };
        return Ok((profile, passed_over));
    }
    let mut message = format!("No installed provisioning profile can sign the app extension {bundle_id}");
    if rejected.is_empty() {
        message.push_str(&format!(" ({exact}): none is for that bundle id.\n"));
    } else {
        let rejected: Vec<String> = rejected.into_iter().map(|(_, line)| line).collect();
        message.push_str(&format!(":\n{}\n", rejected.join("\n")));
    }
    message.push_str(
        "Register the extension's App ID in the Apple Developer portal with the capabilities its entitlements need, \
         then install a profile for it like the app's (same team, certificate and devices), \
         or pick one with --extension-profile=<bundle_id_suffix>:<profile>.",
    );
    Err(message)
}
