//! The entitlements an app or app extension is signed with: what its entitlements file asks for,
//! checked against what the provisioning profile grants.

use super::compile::ProvisionData;
use super::plist::{self, Plist};
use crate::makepad_network::digest::Sha1;
use crate::utils::run_command;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The keys every device signature gets, set from the profile and the bundle id.
const APPLICATION_IDENTIFIER: &str = "application-identifier";
const TEAM_IDENTIFIER: &str = "com.apple.developer.team-identifier";
const GET_TASK_ALLOW: &str = "get-task-allow";

/// Whether push goes to the APNs sandbox or production is up to the profile, not the app.
const APS_ENVIRONMENT: [&str; 2] = ["aps-environment", "com.apple.developer.aps-environment"];

/// An entitlements file: what a bundle asks to be signed with, beyond the base keys.
pub(super) struct Requested {
    pub(super) path: PathBuf,
    entries: Vec<(String, Plist)>,
}

impl Requested {
    pub(super) fn load(path: PathBuf) -> Result<Self, String> {
        let entries = match plist::read_file(&path) {
            Ok(Plist::Dict(entries)) => entries,
            Ok(_) => return Err(format!("Entitlements file {} must contain a dictionary", path.display())),
            Err(e) => return Err(format!("Cannot read entitlements file {}: {e}", path.display())),
        };
        for (key, value) in &entries {
            if key.is_empty() {
                return Err(format!("Entitlements file {} has an empty key", path.display()));
            }
            if mentions_build_setting(value) {
                return Err(format!(
                    "Entitlements file {}: {key} uses an Xcode build setting like $(AppIdentifierPrefix), \
                     which cargo-makepad doesn't expand; write the value out instead",
                    path.display()
                ));
            }
        }
        Ok(Self { path, entries })
    }

    /// The file's entitlements as they are, for simulator builds (nothing checks them there).
    fn to_plist(&self) -> Plist {
        Plist::Dict(self.entries.clone())
    }
}

fn mentions_build_setting(value: &Plist) -> bool {
    match value {
        Plist::String(s) => s.contains("$("),
        Plist::Array(items) => items.iter().any(mentions_build_setting),
        Plist::Dict(entries) => entries.iter().any(|(_, value)| mentions_build_setting(value)),
        _ => false,
    }
}

/// Whether `profile` is for `bundle_id`: its application-identifier is `<team>.<bundle id>`,
/// or a wildcard (`<team>.*`, `<team>.com.example.*`) that covers it.
pub(super) fn profile_covers_bundle(profile: &ProvisionData, bundle_id: &str) -> bool {
    matches_pattern(&profile.app_identifier, &format!("{}.{bundle_id}", profile.team_ident))
}

/// Whether a profile's grant `pattern` allows `value`: an exact match, or a trailing `*` wildcard.
fn matches_pattern(pattern: &str, value: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => value.starts_with(prefix),
        None => pattern == value,
    }
}

/// The entitlements to sign `bundle_id` with on a device: the base keys, plus everything
/// `requested` asks for, each checked against what `profile` grants. `aps-environment` and
/// `get-task-allow` take the profile's values (though a file may turn `get-task-allow` off).
/// `what` names the bundle in messages, and `profile_hint` says how to pass a different profile.
pub(super) fn for_device(
    what: &str,
    bundle_id: &str,
    requested: Option<&Requested>,
    profile: &ProvisionData,
    profile_hint: &str,
) -> Result<Plist, String> {
    let team = &profile.team_ident;
    let profile_name = format!("\"{}\" ({}, {})", profile.name, profile.uuid, profile.path.display());
    if !profile_covers_bundle(profile, bundle_id) {
        return Err(format!(
            "The provisioning profile {profile_name} is for {}, so it can't sign {what} ({team}.{bundle_id}). {profile_hint}",
            profile.app_identifier
        ));
    }
    let granted = |key: &str| profile.entitlements.get(key);
    let app_id = format!("{team}.{bundle_id}");
    let debuggable = !matches!(granted(GET_TASK_ALLOW), Some(Plist::Bool(false)));
    let mut signed = vec![
        (APPLICATION_IDENTIFIER.to_string(), Plist::String(app_id.clone())),
        (TEAM_IDENTIFIER.to_string(), Plist::String(team.clone())),
        (GET_TASK_ALLOW.to_string(), Plist::Bool(debuggable)),
    ];
    let Some(requested) = requested else {
        return Ok(Plist::Dict(signed));
    };

    let mut problems = Vec::new();
    // The keys the build sets itself that the file disagrees with.
    let mut own_keys = Vec::new();
    // The capabilities the App ID lacks, and whether it lacks some `capability` can't name.
    let mut capabilities = Vec::new();
    let mut unnamed_capability = false;
    let mut need_capability = |key: &str| match capability(key) {
        Some(name) => {
            if !capabilities.contains(&name) {
                capabilities.push(name);
            }
        }
        None => unnamed_capability = true,
    };
    for (key, wanted) in &requested.entries {
        let key = key.as_str();
        if key == APPLICATION_IDENTIFIER || key == TEAM_IDENTIFIER {
            let ours = if key == APPLICATION_IDENTIFIER { &app_id } else { team };
            if wanted.as_str() != Some(ours.as_str()) {
                problems.push(format!(
                    "{key}: the file says {}, but the build signs {ours} (set by --org/--app and the profile)",
                    wanted.describe()
                ));
                own_keys.push(key);
            }
            continue;
        }
        // Whether a debugger may attach follows the kind of profile, like aps-environment.
        if key == GET_TASK_ALLOW {
            if *wanted == Plist::Bool(false) {
                set(&mut signed, key, Plist::Bool(false));
            } else if *wanted != Plist::Bool(debuggable) {
                println!(
                    "Signing {what} with {key} = {debuggable} from its provisioning profile (the entitlements file says {})",
                    wanted.describe()
                );
            }
            continue;
        }
        let grant = granted(key);
        if APS_ENVIRONMENT.contains(&key) {
            match grant {
                Some(Plist::String(environment)) => {
                    if wanted.as_str() != Some(environment.as_str()) {
                        println!(
                            "Signing {what} with {key} = {environment} from its provisioning profile (the entitlements file says {})",
                            wanted.describe()
                        );
                    }
                    set(&mut signed, key, Plist::String(environment.clone()));
                }
                _ => {
                    problems.push(format!("{key}: the profile doesn't grant it"));
                    need_capability(key);
                }
            }
            continue;
        }
        match grant {
            Some(grant) => match uncovered(grant, wanted) {
                None => set(&mut signed, key, wanted.clone()),
                Some(detail) => {
                    problems.push(format!("{key}: {detail}"));
                    need_capability(key);
                }
            },
            // Asking for nothing (false, or an empty list) needs no grant.
            None if claims_nothing(wanted) => {}
            None => {
                problems.push(format!("{key}: the profile doesn't grant it"));
                need_capability(key);
            }
        }
    }
    if problems.is_empty() {
        return Ok(Plist::Dict(signed));
    }
    let mut message = format!(
        "The provisioning profile {profile_name} doesn't allow entitlements that {what} ({bundle_id}) asks for in {}:\n",
        requested.path.display()
    );
    for problem in &problems {
        message.push_str(&format!("  - {problem}\n"));
    }
    if !own_keys.is_empty() {
        message.push_str(&format!(
            "Remove {} from the entitlements file, since the build sets {}. ",
            own_keys.join(" and "),
            if own_keys.len() == 1 { "it" } else { "them" }
        ));
    }
    if !capabilities.is_empty() || unnamed_capability {
        let enable = match (capabilities.is_empty(), unnamed_capability) {
            (true, _) => "the capabilities these entitlements need".to_string(),
            (false, false) => capabilities.join(", "),
            (false, true) => format!("{} and the capabilities the other keys need", capabilities.join(", ")),
        };
        message.push_str(&format!(
            "Enable {enable} for the App ID {bundle_id} in the Apple Developer portal (Certificates, Identifiers & Profiles), \
             then download the regenerated profile (or let Xcode refresh it). "
        ));
    }
    message.push_str(profile_hint);
    Err(message)
}

/// Replaces `key`'s value in `entries`, or appends it.
fn set(entries: &mut Vec<(String, Plist)>, key: &str, value: Plist) {
    match entries.iter_mut().find(|(k, _)| k == key) {
        Some(entry) => entry.1 = value,
        None => entries.push((key.to_string(), value)),
    }
}

fn claims_nothing(value: &Plist) -> bool {
    matches!(value, Plist::Bool(false)) || value.as_array().is_some_and(|items| items.is_empty())
}

/// What `wanted` asks for beyond `grant`, or `None` if the grant covers it all. A grant is a
/// `true`, a pattern, or a list of patterns; a list asked for must be covered item by item.
fn uncovered(grant: &Plist, wanted: &Plist) -> Option<String> {
    let covers = |value: &str| match grant {
        Plist::String(pattern) => matches_pattern(pattern, value),
        Plist::Array(patterns) => patterns
            .iter()
            .any(|pattern| pattern.as_str().is_some_and(|pattern| matches_pattern(pattern, value))),
        _ => false,
    };
    match wanted {
        Plist::Bool(false) => None,
        Plist::Bool(true) if *grant == Plist::Bool(true) => None,
        Plist::String(value) if covers(value) => None,
        Plist::Array(items) if items.iter().all(|item| item.as_str().is_some()) => {
            let missing: Vec<&str> = items
                .iter()
                .filter_map(Plist::as_str)
                .filter(|value| !covers(value))
                .collect();
            if missing.is_empty() {
                None
            } else {
                Some(format!(
                    "the profile grants {}, which doesn't cover {}",
                    grant.describe(),
                    missing.join(", ")
                ))
            }
        }
        _ if grant == wanted => None,
        _ => Some(format!(
            "the profile grants {}, not {}",
            grant.describe(),
            wanted.describe()
        )),
    }
}

/// The Developer portal's name for the capability that grants `key`, for the common ones.
fn capability(key: &str) -> Option<String> {
    let name = match key {
        "aps-environment" | "com.apple.developer.aps-environment" => "Push Notifications",
        "com.apple.security.application-groups" => "App Groups",
        "com.apple.developer.usernotifications.communication" => "Communication Notifications",
        "com.apple.developer.usernotifications.time-sensitive" => "Time Sensitive Notifications",
        "com.apple.developer.usernotifications.filtering" => {
            "Notification Service Extension filtering (which needs Apple's approval)"
        }
        "com.apple.developer.associated-domains" => "Associated Domains",
        "keychain-access-groups" => "Keychain Sharing",
        _ => return None,
    };
    Some(name.to_string())
}

/// A short list of what `entitlements` holds, for the build log.
pub(super) fn summary(entitlements: &Plist) -> String {
    let keys: Vec<String> = entitlements
        .as_dict()
        .unwrap_or_default()
        .iter()
        .map(|(key, value)| match value {
            Plist::Bool(true) => key.clone(),
            _ => format!("{key} = {}", value.describe()),
        })
        .collect();
    keys.join(", ")
}

/// Writes `entitlements` to `path` as an XML plist.
pub(super) fn write(path: &Path, entitlements: &Plist) -> Result<(), String> {
    std::fs::write(path, entitlements.to_xml())
        .map_err(|e| format!("Cannot write entitlements file {}: {e}", path.display()))
}

/// The rustc arguments that embed `requested` into a simulator binary `bin`, the way Xcode does
/// it: as XML in `__TEXT,__entitlements` and DER in `__TEXT,__ents_der`. The simulator reads
/// them from there, while a signature with these entitlements would keep the app from launching.
/// The files are named after their contents, so cargo relinks whenever they change.
pub(super) fn simulator_link_args(
    requested: &Requested,
    dir: &Path,
    bin: &str,
) -> Result<Vec<String>, String> {
    let xml = requested.to_plist().to_xml();
    let mut sha1 = Sha1::new();
    sha1.update(xml.as_bytes());
    let hash: String = sha1.finalise()[..8].iter().map(|b| format!("{b:02x}")).collect();
    // One directory per binary, so cleaning up after one never touches another's files.
    let dir = dir.join(bin);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Cannot create directory {}: {e}", dir.display()))?;
    // Drop what earlier builds left, now that the name changes with the contents.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if !entry.file_name().to_string_lossy().starts_with(&format!("{hash}.")) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let xml_path = dir.join(format!("{hash}.xcent"));
    let der_path = dir.join(format!("{hash}.xcent.der"));
    std::fs::write(&xml_path, &xml)
        .map_err(|e| format!("Cannot write {}: {e}", xml_path.display()))?;
    run_command(
        Command::new("/usr/bin/derq")
            .args(["query", "-f", "xml", "-i"])
            .arg(&xml_path)
            .arg("-o")
            .arg(&der_path)
            .arg("--raw"),
    )
    .map_err(|e| format!("Cannot convert {} to DER: {e}", xml_path.display()))?;

    let mut args = Vec::new();
    for (section, path) in [("__entitlements", &xml_path), ("__ents_der", &der_path)] {
        for arg in ["-sectcreate", "__TEXT", section, &path.to_string_lossy()] {
            // -Xlinker passes each one through unchanged, commas and spaces included.
            args.push("-C".to_string());
            args.push("link-arg=-Xlinker".to_string());
            args.push("-C".to_string());
            args.push(format!("link-arg={arg}"));
        }
    }
    Ok(args)
}
