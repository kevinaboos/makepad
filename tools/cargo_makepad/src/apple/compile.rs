use crate::apple::entitlements;
use crate::apple::extensions::{select_profile, BundleConfig};
use crate::apple::plist::{self, Plist};
use crate::apple::{AppleOs, AppleTarget};
use crate::font_assets::{is_font_path, remove_existing_fonts, FontAssetManifest, FontPackage};
use crate::makepad_network::digest::Sha1;
use crate::makepad_shell::*;
use crate::utils::*;
use makepad_micro_serde::{DeJson, JsonValue};
use std::path::{Path, PathBuf};

const IOS_DEPLOYMENT_TARGET: &str = "15.0";

/// Resolve the cargo target directory for apple builds.
/// Defaults to `target/apple` to avoid invalidating desktop build caches.
fn cargo_target_dir(cwd: &Path) -> PathBuf {
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR") {
        let target_dir = PathBuf::from(target_dir);
        if target_dir.is_absolute() {
            target_dir
        } else {
            cwd.join(target_dir)
        }
    } else {
        cwd.join("target").join("apple")
    }
}

pub struct PlistValues {
    pub identifier: String,
    pub display_name: String,
    pub name: String,
    pub executable: String,
    pub version: String,
}

pub struct ParsedProfiles {
    profiles: Vec<ProvisionData>,
    certs: Vec<(String, String)>,
    devices: Vec<Device>,
}

/// A physical device that's connected or paired.
struct Device {
    name: String,
    udid: String,
    /// devicectl's CoreDevice identifier, which cargo-makepad used to list instead of the UDID.
    core_device_id: Option<String>,
}

impl ParsedProfiles {
    /// The profile `v` names: a file if it contains a `/`, else the start of an installed one's UUID.
    fn find_profile(&self, v: &str) -> Result<ProvisionData, String> {
        if v.contains('/') {
            return ProvisionData::parse(&PathBuf::from(v))
                .ok_or_else(|| format!("Cannot read the provisioning profile {v}"));
        }
        self.profiles
            .iter()
            .find(|profile| profile.uuid.starts_with(v))
            .cloned()
            .ok_or_else(|| {
                format!("No installed provisioning profile has a UUID starting with {v}; `cargo makepad apple list` lists them")
            })
    }

    fn cert<'a>(&'a self, v: &'a str) -> Option<&'a str> {
        for cert in &self.certs {
            if cert.0.starts_with(v) {
                return Some(&cert.0);
            }
        }
        Some(v)
    }

    /// The UDID of the device `v` names: by name, UDID or CoreDevice identifier, or the start
    /// of either ID. Anything else is passed on as it is.
    fn device<'a>(&'a self, v: &'a str) -> Result<&'a str, String> {
        let ids = |device: &'a Device| {
            std::iter::once(device.udid.as_str()).chain(device.core_device_id.as_deref())
        };
        let exact: Vec<&Device> = self
            .devices
            .iter()
            .filter(|device| device.name == v || ids(device).any(|id| id == v))
            .collect();
        let matches = if exact.is_empty() {
            self.devices
                .iter()
                .filter(|device| ids(device).any(|id| id.starts_with(v)))
                .collect()
        } else {
            exact
        };
        match matches.as_slice() {
            [] => Ok(v),
            [device] => Ok(&device.udid),
            _ => {
                // Devices of one model share the start of their UDIDs.
                let candidates: Vec<String> = matches
                    .iter()
                    .map(|device| format!("  - {} ({})", device.udid, device.name))
                    .collect();
                Err(format!(
                    "--device={v} matches more than one device; pick one by its UDID:\n{}",
                    candidates.join("\n")
                ))
            }
        }
    }

    pub fn println(&self) {
        println!("--------------  Provisioning profiles found: --------------");
        for prov in &self.profiles {
            println!("Hex: {}", prov.uuid);
            println!("    name: {}", prov.name);
            println!("    team: {}", prov.team_ident);
            println!("    app-identifier: {}", prov.app_identifier);
            println!("    expires: {}", prov.expiration_date);
            // What an app or extension may ask for in its entitlements file.
            let grants = Plist::Dict(
                prov.entitlements
                    .as_dict()
                    .unwrap_or_default()
                    .iter()
                    .filter(|(key, _)| {
                        !matches!(
                            key.as_str(),
                            "application-identifier" | "com.apple.developer.team-identifier"
                        )
                    })
                    .cloned()
                    .collect(),
            );
            println!("    entitlements: {}", entitlements::summary(&grants));
            for device in &prov.devices {
                println!("    device: {}", device);
            }
        }
        println!(
            "\nplease set --profile=<> to the right profile unique hex string start or filename\n"
        );
        println!("-------------- Signing certificates: --------------");

        for cert in &self.certs {
            println!("Hex: {}    Desc: {}", cert.0, cert.1);
        }
        println!(
            "\nplease set --cert=<> to the right signing certificate unique hex string start\n"
        );

        println!("-------------- Devices: --------------");
        for device in &self.devices {
            println!("Hex: {}   Name: {}", device.udid, device.name);
        }
        println!("\nplease set --device=<> to the right device name or hex string, comma separated for multiple\n");
    }
}
fn load_all_provisioning_profiles() -> Vec<ProvisionData> {
    let mut profiles = Vec::new();

    let home_dir = std::env::var("HOME").unwrap();
    // < xcode 16
    let legacy_dir = format!("{}/Library/MobileDevice/Provisioning Profiles", home_dir);
    // >= xcode 16
    let new_dir = format!(
        "{}/Library/Developer/Xcode/UserData/Provisioning Profiles",
        home_dir
    );

    for dir in [legacy_dir, new_dir] {
        let profile_files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().map_or(false, |ext| ext == "mobileprovision"))
                .collect(),
            Err(_) => continue, // skip if the directory doesn't exist
        };

        for file in profile_files {
            if let Some(profile) = ProvisionData::parse(&file) {
                profiles.push(profile);
            }
        }
    }

    profiles
}
pub fn parse_profiles() -> Result<ParsedProfiles, String> {
    let profiles = load_all_provisioning_profiles();
    let mut certs = Vec::new();
    let cwd = std::env::current_dir().unwrap();
    let identities = shell_env_cap(
        &[],
        &cwd,
        "security",
        &["find-identity", "-v", "-p", "codesigning"],
    )?;
    for line in identities.split('\n') {
        if let Some(cert) = line.split(')').nth(1) {
            if let Some(cert) = cert.trim().split(' ').next() {
                if let Some(name) = line.split('"').nth(1) {
                    certs.push((cert.trim().into(), name.into()));
                }
            }
        }
    }

    let mut devices = list_physical_devices(&cwd)?;

    // Also discover devices via ios-deploy for older iOS versions (< 17)
    if let Ok(ios_deploy_list) = shell_env_cap(
        &[],
        &cwd,
        "ios-deploy",
        &["-c", "--timeout", "3", "--no-wifi"],
    ) {
        for line in ios_deploy_list.split('\n') {
            if let Some(idx) = line.find("Found ") {
                let rest = &line[idx + "Found ".len()..];
                if let Some(end) = rest.find(' ') {
                    let udid = rest[..end].to_string();
                    // Don't add if already present (devicectl UUID format differs from UDID)
                    if !devices.iter().any(|device| device.udid == udid) {
                        let name = line
                            .split("a.k.a. '")
                            .nth(1)
                            .and_then(|s| s.split('\'').next())
                            .unwrap_or("iOS Device")
                            .to_string();
                        devices.push(Device { name, udid, core_device_id: None });
                    }
                }
            }
        }
    }

    Ok(ParsedProfiles {
        profiles,
        certs,
        devices,
    })
}

/// Every physical device `devicectl` knows. Its table has names with spaces and UDIDs of
/// varying shapes, so this reads its JSON output instead.
fn list_physical_devices(cwd: &Path) -> Result<Vec<Device>, String> {
    let json_path = std::env::temp_dir().join(format!("cargo-makepad-devices-{}.json", std::process::id()));
    let json_arg = json_path.to_string_lossy().to_string();
    let listed = shell_env_cap(
        &[],
        cwd,
        "xcrun",
        &["devicectl", "list", "devices", "--quiet", "--json-output", &json_arg],
    );
    let json = std::fs::read_to_string(&json_path);
    let _ = std::fs::remove_file(&json_path);
    listed?;
    let json = json.map_err(|e| format!("Cannot read the device list from devicectl: {e}"))?;
    let value = JsonValue::deserialize_json_lenient(&json)
        .map_err(|e| format!("Cannot parse the device list from devicectl: {e:?}"))?;
    let mut devices = Vec::new();
    let listed = value.key("result").and_then(|result| result.key("devices"));
    for device in listed.and_then(JsonValue::as_array).map(Vec::as_slice).unwrap_or_default() {
        // Newer Xcodes put everything under `properties` and deprecate the older keys.
        let properties = device.key("properties");
        let hardware = properties
            .and_then(|properties| properties.key("hardware"))
            .or_else(|| device.key("hardwareProperties"));
        let field = |value: Option<&JsonValue>, key: &str| {
            value.and_then(|value| value.key(key)).and_then(JsonValue::as_str).map(str::to_string)
        };
        if field(hardware, "reality").as_deref() != Some("physical") {
            continue;
        }
        let core_device_id = field(Some(device), "identifier");
        let Some(udid) = field(hardware, "udid").or_else(|| core_device_id.clone()) else {
            continue;
        };
        let name = field(properties.and_then(|properties| properties.key("state")), "name")
            .or_else(|| field(device.key("deviceProperties"), "name"))
            .unwrap_or_else(|| "iOS Device".to_string());
        devices.push(Device { name, udid, core_device_id });
    }
    Ok(devices)
}
/*
pub fn list_profiles()->Result<(), String>{
    let cwd = std::env::current_dir().unwrap();
    let home_dir = std::env::var("HOME").unwrap();
    let profile_dir = format!("{}/Library/MobileDevice/Provisioning Profiles/", home_dir);

    let profiles = std::fs::read_dir(profile_dir).unwrap();

    println!("--------------  Scanning profiles: --------------");

    for profile in profiles {
        // lets read it
        let profile_path = profile.unwrap().path();
        if let Some(prov) = ProvisionData::parse(&profile_path) {
            println!("Profile: {}", prov.uuid);
            println!("    team: {}", prov.team_ident);
            println!("    app-identifier: {}", prov.app_identifier);
            for device in prov.devices{
                println!("    device: {}", device);
            }
        }
    }
    println!("please set --profile=<> to the right profile hex string start or filename\n");
    // parse identities for code signing
    println!("-------------- Scanning signing certificates: --------------");

    shell_env(&[], &cwd, "security", &[
        "find-identity",
        "-v",
        "-p",
        "codesigning"
    ]) ?;
    println!("please set --cert=<> to the right signing certificate hex string start\n");

    println!("--------------  Scanning devices identifiers: --------------");
    shell_env(&[], &cwd, "xcrun", &[
        "devicectl",
        "list",
        "devices",
    ]) ?;
    println!("please set --device=<> to the right device hex string or name, multiple comma separated without spaces: a,b,c\n");

    Ok(())
}
*/
impl PlistValues {
    pub(super) fn to_plist_file(&self, os: AppleOs) -> String {
        match os {
            AppleOs::Tvos => self.to_tvos_plist_file(),
            AppleOs::Ios => self.to_ios_plist_file(),
        }
    }

    fn to_ios_plist_file(&self) -> String {
        format!(
            r#"
            <?xml version="1.0" encoding="UTF-8"?>
            <!DOCTYPE plist PUBLIC "-//Apple Computer//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
            <plist version="1.0">
            <dict>
                <key>CFBundleIdentifier</key>
                <string>{identifier}</string>
                <key>CFBundleDisplayName</key>
                <string>{display_name}</string>
                <key>CFBundleName</key>
                <string>{name}</string>
                <key>CFBundleExecutable</key>
                <string>{executable}</string>
                <key>CFBundleVersion</key>
                <string>{version}</string>
                <key>CFBundleShortVersionString</key>
                <string>{version}</string>
                <key>CFBundleDevelopmentRegion</key>
                <string>en</string>
                <key>CFBundleIconName</key>
                <string>AppIcon</string>
                <key>UILaunchStoryboardName</key>
                <string></string>
                <key>CFBundleSupportedPlatforms</key>
                <array>
                    <string>iPhoneOS</string>
                </array>
                <key>DTCompiler</key>
                <string>com.apple.compilers.llvm.clang.1_0</string>
                <key>DTPlatformBuild</key>
                <string>22A3362</string>
                <key>DTPlatformName</key>
                <string>iphoneos</string>
                <key>DTPlatformVersion</key>
                <string>26.0</string>
                <key>DTSDKBuild</key>
                <string>22A3362</string>
                <key>DTSDKName</key>
                <string>iphoneos26.0</string>
                <key>DTXcode</key>
                <string>1600</string>
                <key>DTXcodeBuild</key>
                <string>16A242d</string>
                <key>LSEnvironment</key>
                <dict>
                    <key>RUST_BACKTRACE</key>
                    <string>1</string>
                </dict>
                <key>LSRequiresIPhoneOS</key>
                <true/>
                <key>MinimumOSVersion</key>
                <string>15.0</string>
                <key>UIApplicationSceneManifest</key>
                <dict>
                    <key>UIApplicationSupportsMultipleScenes</key>
                    <false/>
                    <key>UISceneConfigurations</key>
                    <dict>
                        <key>UIWindowSceneSessionRoleApplication</key>
                        <array>
                            <dict>
                                <key>UISceneConfigurationName</key>
                                <string>Default Configuration</string>
                                <key>UISceneDelegateClassName</key>
                                <string>MakepadSceneDelegate</string>
                            </dict>
                        </array>
                    </dict>
                </dict>
                <key>UIApplicationSupportsIndirectInputEvents</key>
                <true/>
                <key>UIDeviceFamily</key>
                <array>
                    <integer>1</integer>
                    <integer>2</integer>
                </array>
                <key>UIRequiredDeviceCapabilities</key>
                <array>
                    <string>arm64</string>
                </array>
                <key>UISupportedInterfaceOrientations~ipad</key>
                <array>
                    <string>UIInterfaceOrientationPortrait</string>
                    <string>UIInterfaceOrientationPortraitUpsideDown</string>
                    <string>UIInterfaceOrientationLandscapeLeft</string>
                    <string>UIInterfaceOrientationLandscapeRight</string>
                </array>
                <key>UISupportedInterfaceOrientations~iphone</key>
                <array>
                    <string>UIInterfaceOrientationPortrait</string>
                    <string>UIInterfaceOrientationLandscapeLeft</string>
                    <string>UIInterfaceOrientationLandscapeRight</string>
                </array>
                <key>NSLocationAlwaysAndWhenInUseUsageDescription</key>
                <string>For basic location access.</string>
                <key>NSLocationWhenInUseUsageDescription</key>
                <string>For basic location access.</string>
                <key>NSLocationUsageDescription</key>
                <string>For basic location access.</string>
                <key>NSLocationDefaultAccuracyReduced</key>
                <false/>
                <key>NSFaceIDUsageDescription</key>
                <string>For biometric authentication</string>
                <key>NSCameraUsageDescription</key>
                <string>This app needs access to the camera for video capture functionality.</string>
                <key>NSMicrophoneUsageDescription</key>
                <string>This app needs access to the microphone for audio recording functionality.</string>
            </dict>
            </plist>"#,
            identifier = self.identifier,
            display_name = self.display_name,
            name = self.name,
            executable = self.executable,
            version = self.version,
        )
    }
    fn to_tvos_plist_file(&self) -> String {
        format!(
            r#"
            <?xml version="1.0" encoding="UTF-8"?>
            <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
            <plist version="1.0">
            <dict>
            <key>BuildMachineOSBuild</key>
            <string>23B2082</string>
            <key>CFBundleDevelopmentRegion</key>
            <string>en</string>
            <key>CFBundleExecutable</key>
            <string>{executable}</string>
            <key>CFBundleIdentifier</key>
            <string>{identifier}</string>
            <key>CFBundleInfoDictionaryVersion</key>
            <string>6.0</string>
            <key>CFBundleDisplayName</key>
            <string>{display_name}</string>
            <key>CFBundleName</key>
            <string>{name}</string>
            <key>CFBundlePackageType</key>
            <string>APPL</string>
            <key>CFBundleShortVersionString</key>
            <string>{version}</string>
            <key>CFBundleSupportedPlatforms</key>
            <array>
            <string>AppleTVOS</string>
            </array>
            <key>CFBundleVersion</key>
            <string>{version}</string>
            <key>DTCompiler</key>
            <string>com.apple.compilers.llvm.clang.1_0</string>
            <key>DTPlatformBuild</key>
            <string>21J351</string>
            <key>DTPlatformName</key>
            <string>appletvos</string>
            <key>DTPlatformVersion</key>
            <string>15.0</string>
            <key>DTSDKBuild</key>
            <string>21J351</string>
            <key>DTSDKName</key>
            <string>appletvos17.0</string>
            <key>DTXcode</key>
            <string>1501</string>
            <key>DTXcodeBuild</key>
            <string>15A507</string>
            <key>LSRequiresIPhoneOS</key>
            <true/>
            <key>MinimumOSVersion</key>
            <string>15.0</string>
            <key>UIApplicationSceneManifest</key>
            <dict>
            <key>UIApplicationSupportsMultipleScenes</key>
            <false/>
            <key>UISceneConfigurations</key>
            <dict>
            <key>UIWindowSceneSessionRoleApplication</key>
            <array>
            <dict>
            <key>UISceneConfigurationName</key>
            <string>Default Configuration</string>
            <key>UISceneDelegateClassName</key>
            <string>MakepadSceneDelegate</string>
            </dict>
            </array>
            </dict>
            </dict>
            <key>UIDeviceFamily</key>
            <array>
            <integer>3</integer>
            </array>
            <key>UILaunchScreen</key>
            <dict>
            <key>UILaunchScreen</key>
            <dict/>
            </dict>
            <key>UIRequiredDeviceCapabilities</key>
            <array>
            <string>arm64</string>
            </array>
            <key>UIUserInterfaceStyle</key>
            <string>Automatic</string>
            </dict>
            </plist>"#,
            identifier = self.identifier,
            display_name = self.display_name,
            name = self.name,
            executable = self.executable,
            version = self.version,
        )
    }
}

/// Generate and compile an Asset Catalog with AppIcon for iOS.
///
/// Two sources are supported, in priority order:
/// 1. A project-supplied catalog at `<crate>/packaging/ios/icons/Assets.xcassets/`
///    with an `AppIcon.appiconset/` inside. This is preferred because iOS
///    icons must be fully opaque with no baked-in rounded corners — the
///    macOS-style `resources/icon_1024.png` (transparent corners, baked
///    squircle, drop shadow) renders with a black border on iOS.
/// 2. Fallback: synthesize a catalog from `resources/icon_1024.png`.
fn generate_app_icon_xcassets(app_dir: &Path, build_crate: &str) -> Result<bool, String> {
    let crate_dir = get_crate_dir(build_crate)?;

    let project_xcassets = crate_dir
        .join("packaging")
        .join("ios")
        .join("icons")
        .join("Assets.xcassets");
    if project_xcassets.join("AppIcon.appiconset").is_dir() {
        let xcassets = app_dir.join("Assets.xcassets");
        cp_all(&project_xcassets, &xcassets, false)?;
        copy_loose_iphone_icons(&xcassets.join("AppIcon.appiconset"), app_dir)?;
        return compile_xcassets(&xcassets, app_dir);
    }

    let res = crate_dir.join("resources");
    let icon_1024 = res.join("icon_1024.png");
    if !icon_1024.is_file() {
        return Ok(false);
    }

    // Build Assets.xcassets/AppIcon.appiconset/
    let xcassets = app_dir.join("Assets.xcassets");
    let appiconset = xcassets.join("AppIcon.appiconset");
    mkdir(&appiconset)?;

    // Copy available icon PNGs
    let sizes: &[(&str, &str)] = &[("icon_1024.png", "icon_1024.png")];
    for (src_name, dst_name) in sizes {
        let src = res.join(src_name);
        if src.is_file() {
            cp(&src, &appiconset.join(dst_name), false)?;
        }
    }

    // Contents.json — universal+platform entry for iOS 16+, classic
    // idiom entries for iOS 15 and earlier (actool scales from 1024px).
    let contents_json = r#"{
  "images": [
    {
      "filename": "icon_1024.png",
      "idiom": "universal",
      "platform": "ios",
      "size": "1024x1024"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "iphone",
      "scale": "2x",
      "size": "20x20"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "iphone",
      "scale": "3x",
      "size": "20x20"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "iphone",
      "scale": "2x",
      "size": "29x29"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "iphone",
      "scale": "3x",
      "size": "29x29"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "iphone",
      "scale": "2x",
      "size": "40x40"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "iphone",
      "scale": "3x",
      "size": "40x40"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "iphone",
      "scale": "2x",
      "size": "60x60"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "iphone",
      "scale": "3x",
      "size": "60x60"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "ipad",
      "scale": "1x",
      "size": "20x20"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "ipad",
      "scale": "2x",
      "size": "20x20"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "ipad",
      "scale": "1x",
      "size": "29x29"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "ipad",
      "scale": "2x",
      "size": "29x29"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "ipad",
      "scale": "1x",
      "size": "40x40"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "ipad",
      "scale": "2x",
      "size": "40x40"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "ipad",
      "scale": "2x",
      "size": "76x76"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "ipad",
      "scale": "2x",
      "size": "83.5x83.5"
    },
    {
      "filename": "icon_1024.png",
      "idiom": "ios-marketing",
      "scale": "1x",
      "size": "1024x1024"
    }
  ],
  "info": {
    "author": "cargo-makepad",
    "version": 1
  }
}"#;
    write_text(&appiconset.join("Contents.json"), contents_json)?;

    // Root Contents.json for Assets.xcassets
    write_text(
        &xcassets.join("Contents.json"),
        r#"{"info":{"author":"cargo-makepad","version":1}}"#,
    )?;

    compile_xcassets(&xcassets, app_dir)
}

/// Copy the iPhone/iPad primary icon PNGs from a project-supplied
/// AppIcon.appiconset into the bundle root with iOS's conventional
/// `<basename>@<scale>x[~ipad].png` filenames. These act as a fallback for
/// the CFBundleIcons entries actool merges into Info.plist, so iOS can
/// still find an icon if `Assets.car` is missing, stale, or unreadable.
/// Source filenames not present are silently skipped.
fn copy_loose_iphone_icons(appiconset: &Path, app_dir: &Path) -> Result<(), String> {
    let pairs: &[(&str, &str)] = &[
        ("AppIcon120x120.png", "AppIcon60x60@2x.png"),
        ("AppIcon180x180.png", "AppIcon60x60@3x.png"),
        ("AppIcon152x152.png", "AppIcon76x76@2x~ipad.png"),
        ("AppIcon167x167.png", "AppIcon83.5x83.5@2x~ipad.png"),
    ];
    for (src_name, dst_name) in pairs {
        let src = appiconset.join(src_name);
        if src.is_file() {
            cp(&src, &app_dir.join(dst_name), false)?;
        }
    }
    Ok(())
}

/// Invoke `actool` to compile an Assets.xcassets directory into `Assets.car`
/// inside `app_dir`, then merge actool's partial Info.plist (which contains
/// the CFBundleIcons keys iOS 15 expects) into the app's main Info.plist.
fn compile_xcassets(xcassets: &Path, app_dir: &Path) -> Result<bool, String> {
    let cwd = std::env::current_dir().unwrap();
    shell_env_cap(
        &[],
        &cwd,
        "xcrun",
        &[
            "actool",
            &xcassets.to_string_lossy(),
            "--compile",
            &app_dir.to_string_lossy(),
            "--platform",
            "iphoneos",
            "--minimum-deployment-target",
            IOS_DEPLOYMENT_TARGET,
            "--app-icon",
            "AppIcon",
            "--output-partial-info-plist",
            &app_dir.join("actool-Info.plist").to_string_lossy(),
        ],
    )?;

    let actool_plist = app_dir.join("actool-Info.plist");
    if actool_plist.is_file() {
        let main_plist = app_dir.join("Info.plist");
        shell_env_cap(
            &[],
            &cwd,
            "/usr/libexec/PlistBuddy",
            &[
                "-c",
                &format!("Merge {}", actool_plist.to_string_lossy()),
                &main_plist.to_string_lossy(),
            ],
        )?;
    }

    Ok(true)
}

pub struct IosBuildResult {
    pub app_dir: PathBuf,
    pub build_dir: PathBuf,
    pub plist: PlistValues,
    pub dst_bin: PathBuf,
    pub font_manifest: FontAssetManifest,
}

/// Builds the app's binary and its extensions' binaries, and bundles them with the app's
/// Info.plist and icons. On the simulator, binaries embed their entitlements files.
pub fn build(
    stable: bool,
    org: &str,
    product: &str,
    args: &[String],
    apple_target: AppleTarget,
    config: &BundleConfig,
) -> Result<IosBuildResult, String> {
    let build_crate = get_build_crate_from_args(args)?;
    let cwd = std::env::current_dir().unwrap();
    let info_plist = config.info_plist.as_ref();
    let info_plist_requests = if matches!(apple_target.os(), AppleOs::Ios) {
        crate::apple::info_plist::collect_requests(build_crate, apple_target.toolchain(), args)?
    } else {
        Vec::new()
    };
    let binary_name = config.app_bin.clone();

    // Capitalize the first letter for the user-visible name (CFBundleDisplayName /
    // CFBundleName) so the iOS home-screen icon doesn't show a lowercased crate name,
    // while keeping the bundle identifier lowercase so existing provisioning profiles
    // still match.
    let display_name = {
        let mut chars = product.chars();
        match chars.next() {
            Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    };
    let plist = PlistValues {
        identifier: format!("{org}.{product}").to_string(),
        display_name: display_name.clone(),
        name: display_name,
        executable: binary_name.clone(),
        version: "1.0.0".to_string(),
    };
    let generated_plist = plist.to_plist_file(apple_target.os());
    let plist_contents = match info_plist {
        Some(overrides) => overrides.merge(&generated_plist)?,
        None => generated_plist,
    };
    let plist_contents = crate::apple::info_plist::merge_requests(
        &plist_contents,
        &info_plist_requests,
        &plist.identifier,
    )?;

    let target_dir = cargo_target_dir(&cwd);
    let target_dir_str = target_dir.to_string_lossy().to_string();
    let target_dir_arg = format!("--target-dir={target_dir_str}");
    let target_opt = format!("--target={}", apple_target.toolchain());
    let profile = get_profile_from_args(args);

    let mut rust_env = vec![
        ("RUST_BACKTRACE", "1"),
        // The aws-lc-sys crate requires the cmake builder (not the cc builder)
        // for iOS/tvOS cross-compilation targets.
        ("AWS_LC_SYS_CMAKE_BUILDER", "1"),
    ];
    if matches!(apple_target.os(), AppleOs::Ios) {
        rust_env.push(("IPHONEOS_DEPLOYMENT_TARGET", IOS_DEPLOYMENT_TARGET));
        rust_env.push(("IPHONESIMULATOR_DEPLOYMENT_TARGET", IOS_DEPLOYMENT_TARGET));
    }

    // The app's binary first, then its extensions' binaries.
    let bins: Vec<&str> = std::iter::once(binary_name.as_str())
        .chain(config.extensions.iter().map(|ext| ext.bin.as_str()))
        .collect();
    if !config.extensions.is_empty() {
        let appexes: Vec<String> = config
            .extensions
            .iter()
            .map(|ext| format!("`{}` as PlugIns/{}.appex", ext.bin, ext.name))
            .collect();
        println!("Bundling `{binary_name}` as the app, {}", appexes.join(", "));
    }
    // Simulator binaries carry their entitlements in a section, which only the binary's own link
    // can add. `cargo rustc` passes the linker arguments to that one binary, so other crates'
    // builds (and RUSTFLAGS from the app's .cargo/config.toml) stay as they are.
    let mut link_args: Vec<Vec<String>> = vec![Vec::new(); bins.len()];
    if apple_target.is_simulator() {
        let dir = target_dir.join(format!(
            "makepad-apple-app/{}/{profile}/entitlements",
            apple_target.toolchain()
        ));
        let requested = std::iter::once(config.entitlements.as_ref())
            .chain(config.extensions.iter().map(|ext| ext.entitlements.as_ref()));
        for ((bin, requested), link_args) in bins.iter().zip(requested).zip(&mut link_args) {
            if let Some(requested) = requested {
                *link_args = entitlements::simulator_link_args(requested, &dir, bin)?;
            }
        }
    }

    // Channel resolution lives on AppleTarget: tvOS always nightly (build-std),
    // iOS stable unless `--nightly`. This keeps the build channel consistent
    // with what `install-toolchain` provisioned for the same target.
    let cargo_args = |command: &'static str| {
        let mut args_out: Vec<String> = ["run", apple_target.rust_channel(stable), "cargo", command]
            .iter()
            .map(|arg| arg.to_string())
            .collect();
        args_out.push(target_opt.clone());
        args_out.push(target_dir_arg.clone());
        args_out
    };
    let build_std = |args_out: &mut Vec<String>| {
        if apple_target.needs_build_std() {
            args_out.push("-Z".to_string());
            args_out.push("build-std=std".to_string());
        }
    };
    if link_args.iter().all(Vec::is_empty) {
        let mut args_out = cargo_args("build");
        args_out.extend(args.iter().cloned());
        // Without extensions this is the plain build it always was.
        if !config.extensions.is_empty() {
            for bin in &bins {
                args_out.push("--bin".to_string());
                args_out.push(bin.to_string());
            }
        }
        build_std(&mut args_out);
        let args_out: Vec<&str> = args_out.iter().map(String::as_str).collect();
        shell_env(&rust_env, &cwd, "rustup", &args_out)?;
    } else {
        for (bin, link_args) in bins.iter().zip(&link_args) {
            let mut args_out = cargo_args("rustc");
            args_out.extend(without_bin_selection(args));
            args_out.push("--bin".to_string());
            args_out.push(bin.to_string());
            build_std(&mut args_out);
            if !link_args.is_empty() {
                args_out.push("--".to_string());
                args_out.extend(link_args.iter().cloned());
            }
            let args_out: Vec<&str> = args_out.iter().map(String::as_str).collect();
            shell_env(&rust_env, &cwd, "rustup", &args_out)?;
        }
    }

    // Read the application contract directly from the freshly linked Mach-O before copying or
    // signing can transform the binary.
    let build_dir = target_dir.join(format!("{}/{profile}/", apple_target.toolchain()));
    let src_bin = target_dir.join(format!(
        "{}/{profile}/{binary_name}",
        apple_target.toolchain()
    ));
    let font_manifest = FontAssetManifest::from_native_file(&src_bin)?;

    let app_dir = target_dir.join(format!(
        "makepad-apple-app/{}/{profile}/{build_crate}.app",
        apple_target.toolchain()
    ));
    mkdir(&app_dir)?;

    let plist_file = app_dir.join("Info.plist");
    write_text(&plist_file, &plist_contents)?;

    if matches!(apple_target.os(), AppleOs::Ios) {
        match generate_app_icon_xcassets(&app_dir, build_crate) {
            Ok(true) => {}
            Ok(false) => {
                eprintln!(
                    "warning: no icon_1024.png in resources/. iOS app will use default icon."
                );
            }
            Err(e) => {
                eprintln!("warning: failed to compile app icon asset catalog: {e}");
            }
        }
    }

    let dst_bin = app_dir.join(binary_name.clone());

    cp(&src_bin, &dst_bin, false)?;

    // PlugIns holds exactly the configured extensions, so a removed one doesn't linger.
    let plugins_dir = app_dir.join("PlugIns");
    if plugins_dir.exists() {
        rmdir(&plugins_dir)?;
    }
    if !config.extensions.is_empty() {
        let app_plist = plist::parse(&plist_contents)
            .map_err(|e| format!("Cannot read the app's generated Info.plist: {e}"))?;
        for ext in &config.extensions {
            ext.bundle(
                &app_dir,
                &plist.identifier,
                &app_plist,
                apple_target,
                &build_dir.join(&ext.bin),
            )?;
        }
    }

    Ok(IosBuildResult {
        build_dir,
        app_dir,
        plist,
        dst_bin,
        font_manifest,
    })
}

/// `args` without the cargo flags that pick binaries, for a `cargo rustc` that picks one itself.
fn without_bin_selection(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--bin" {
            args.next();
        } else if arg != "--bins" && !arg.starts_with("--bin=") {
            out.push(arg.clone());
        }
    }
    out
}

/// Builds the app for the simulator, ready to install: binaries, Info.plist, resources and
/// extensions, signed ad hoc when it has extensions or entitlements.
pub fn build_for_simulator(
    stable: bool,
    org: &str,
    app: Option<String>,
    args: &[String],
    apple_target: AppleTarget,
) -> Result<IosBuildResult, String> {
    let cwd = std::env::current_dir().unwrap();
    let build_crate = get_build_crate_from_args(args)?;
    let config = BundleConfig::load(&cwd, build_crate, apple_target.os())?;
    let app = app.unwrap_or_else(|| config.app_bin.clone());
    let result = build(stable, org, &app, args, apple_target, &config)?;
    copy_resources(
        &result.app_dir,
        build_crate,
        &result.build_dir,
        apple_target,
        &result.font_manifest,
    )?;
    if config.has_extras() {
        // Extensions are nested code, so they're signed before the app that seals them.
        // These signatures carry no entitlements: the simulator reads those from the binaries.
        for ext in &config.extensions {
            codesign(&cwd, "-", None, &ext.appex_dir(&result.app_dir))?;
        }
        codesign(&cwd, "-", None, &result.app_dir)?;
    }
    Ok(result)
}

/// Signs `path` (a binary or a bundle) with `identity`, `-` meaning ad hoc.
fn codesign(cwd: &Path, identity: &str, entitlements: Option<&Path>, path: &Path) -> Result<(), String> {
    let mut args = vec!["--force", "--timestamp=none", "--sign", identity];
    let entitlements = entitlements.map(|path| path.to_string_lossy().to_string());
    if let Some(entitlements) = &entitlements {
        args.extend(["--entitlements", entitlements.as_str(), "--generate-entitlement-der"]);
    }
    let path = path.to_string_lossy();
    args.push(&path);
    shell_env_cap(&[], cwd, "codesign", &args)?;
    Ok(())
}

pub fn run_on_sim(
    apple_args: AppleArgs,
    args: &[String],
    apple_target: AppleTarget,
) -> Result<(), String> {
    let Some(org) = apple_args.org else {
        return Err("Please set --org=org before run-sim.".to_string());
    };

    let result = build_for_simulator(apple_args.stable, &org, apple_args.app, args, apple_target)?;
    let app_dir = result.app_dir.into_os_string().into_string().unwrap();
    // --device picks a simulator by name or UDID; without it, the booted one.
    let simulator = apple_args.device_identifier.as_deref().unwrap_or("booted");

    let cwd = std::env::current_dir().unwrap();
    shell_env(
        &[],
        &cwd,
        "xcrun",
        &["simctl", "install", simulator, &app_dir],
    )?;

    shell_env(
        &[],
        &cwd,
        "xcrun",
        &[
            "simctl",
            "launch",
            "--console",
            simulator,
            &result.plist.identifier,
        ],
    )?;

    Ok(())
}

/// An installed provisioning profile: who and what it lets sign, and with which entitlements.
#[derive(Clone, Debug)]
pub(super) struct ProvisionData {
    pub(super) name: String,
    pub(super) team_ident: String,
    /// `<team>.<bundle id>`, or a wildcard like `<team>.*`.
    pub(super) app_identifier: String,
    pub(super) devices: Vec<String>,
    /// Enterprise profiles run on any device.
    pub(super) provisions_all_devices: bool,
    /// The SHA-1 of each certificate that may sign with it, in uppercase hex.
    pub(super) certificates: Vec<String>,
    /// ISO 8601 in UTC, as the profile has them.
    pub(super) creation_date: String,
    pub(super) expiration_date: String,
    /// What signatures made with it may contain.
    pub(super) entitlements: Plist,
    pub(super) path: PathBuf,
    pub(super) uuid: String,
}

impl ProvisionData {
    pub(super) fn parse(path: &PathBuf) -> Option<ProvisionData> {
        let bytes = std::fs::read(path).ok()?;
        // The plist sits unencrypted in the profile's CMS envelope; `security` decodes the
        // rare one that can't be read in place.
        let embedded = || {
            let start = find(&bytes, b"<?xml")?;
            let end = start + find(&bytes[start..], b"</plist>")? + b"</plist>".len();
            plist::parse(std::str::from_utf8(&bytes[start..end]).ok()?).ok()
        };
        let decoded = || {
            let cwd = std::env::current_dir().ok()?;
            let path = path.to_str()?;
            let xml = shell_env_cap(&[], &cwd, "security", &["cms", "-D", "-i", path]).ok()?;
            plist::parse(&xml).ok()
        };
        let profile = embedded().or_else(decoded)?;

        let string = |value: Option<&Plist>| value.and_then(Plist::as_str).map(str::to_string);
        let strings = |key: &str| -> Vec<String> {
            profile
                .get(key)
                .and_then(Plist::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        };
        let date = |key: &str| match profile.get(key) {
            Some(Plist::Date(date)) => date.clone(),
            _ => String::new(),
        };
        let entitlements = profile
            .get("Entitlements")
            .cloned()
            .unwrap_or(Plist::Dict(Vec::new()));
        let team_ident = strings("TeamIdentifier")
            .into_iter()
            .next()
            .or_else(|| string(entitlements.get("com.apple.developer.team-identifier")))?;
        let certificates = profile
            .get("DeveloperCertificates")
            .and_then(Plist::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(|certificate| match certificate {
                Plist::Data(der) => {
                    let mut sha1 = Sha1::new();
                    sha1.update(der);
                    Some(sha1.finalise().iter().map(|byte| format!("{byte:02X}")).collect())
                }
                _ => None,
            })
            .collect();
        Some(ProvisionData {
            name: string(profile.get("Name")).unwrap_or_default(),
            app_identifier: string(entitlements.get("application-identifier"))?,
            uuid: string(profile.get("UUID"))?,
            devices: strings("ProvisionedDevices"),
            provisions_all_devices: profile.get("ProvisionsAllDevices") == Some(&Plist::Bool(true)),
            certificates,
            creation_date: date("CreationDate"),
            expiration_date: date("ExpirationDate"),
            team_ident,
            entitlements,
            path: path.clone(),
        })
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

pub fn copy_resources(
    app_dir: &Path,
    build_crate: &str,
    build_dir: &Path,
    apple_target: AppleTarget,
    font_manifest: &FontAssetManifest,
) -> Result<(), String> {
    remove_existing_fonts(&app_dir.join("makepad"))?;
    let mut font_package = FontPackage::new(font_manifest);

    let build_crate_dir = get_crate_dir(build_crate)?;
    add_apple_resources_dir(
        app_dir,
        build_crate,
        &build_crate_dir.join("resources"),
        &mut font_package,
    )?;
    add_apple_font_assets_dir(
        app_dir,
        build_crate,
        &build_crate_dir.join("fonts"),
        &build_crate_dir.join("resources"),
        &mut font_package,
    )?;

    let deps = get_crate_dep_dirs(build_crate, &build_dir, apple_target.toolchain());
    for (name, dep_dir) in deps.iter() {
        add_apple_resources_dir(
            app_dir,
            name,
            &dep_dir.join("resources"),
            &mut font_package,
        )?;
        add_apple_font_assets_dir(
            app_dir,
            name,
            &dep_dir.join("fonts"),
            &dep_dir.join("resources"),
            &mut font_package,
        )?;
    }

    font_package.finish()?.print();
    Ok(())
}

fn add_apple_resources_dir(
    app_dir: &Path,
    crate_name: &str,
    source_dir: &Path,
    font_package: &mut FontPackage<'_>,
) -> Result<(), String> {
    let crate_name = crate_name.replace('-', "_");
    font_package.copy_tree_filtered(
        source_dir,
        &app_dir.join(format!("makepad/{crate_name}/resources")),
        &format!("{crate_name}/resources"),
        |relative| relative.starts_with("android"),
        |_| Ok(()),
    )
}

fn add_apple_font_assets_dir(
    app_dir: &Path,
    crate_name: &str,
    source_dir: &Path,
    resource_dir: &Path,
    font_package: &mut FontPackage<'_>,
) -> Result<(), String> {
    let crate_name = crate_name.replace('-', "_");
    let dst_dir = app_dir.join(format!("makepad/{crate_name}/fonts"));
    font_package.copy_tree_filtered(
        source_dir,
        &dst_dir,
        &format!("{crate_name}/fonts"),
        |relative| {
            let supported = relative
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| {
                    matches!(
                        extension.to_ascii_lowercase().as_str(),
                        "ttf" | "otf" | "ttc" | "woff" | "woff2"
                    )
                })
                .unwrap_or(false);
            !supported || (!is_font_path(relative) && resource_dir.join(relative).is_file())
        },
        |_| Ok(()),
    )
}

#[cfg(test)]
mod font_asset_tests {
    use super::add_apple_resources_dir;
    use crate::font_assets::{FontAssetManifest, FontPackage};
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn apple_bundle_resources_use_the_manifest_allowlist() {
        let manifest = FontAssetManifest::parse(
            b"format=makepad.font-assets.v1\nset=Latin\nasset=demo_app/resources/latin.otf\n",
        )
        .unwrap();
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "cargo-makepad-apple-fonts-{}-{serial}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let source = root.join("source");
        let app_dir = root.join("Demo.app");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("latin.otf"), b"latin").unwrap();
        fs::write(source.join("international.otf"), b"international").unwrap();
        fs::write(source.join("data.bin"), b"data").unwrap();

        let mut package = FontPackage::new(&manifest);
        add_apple_resources_dir(&app_dir, "demo-app", &source, &mut package).unwrap();
        package.finish().unwrap();

        let resources = app_dir.join("makepad/demo_app/resources");
        assert!(resources.join("latin.otf").is_file());
        assert!(!resources.join("international.otf").exists());
        assert!(resources.join("data.bin").is_file());
        let _ = fs::remove_dir_all(root);
    }
}

pub struct AppleArgs {
    pub stable: bool,
    pub _apple_os: AppleOs,
    pub signing_identity: Option<String>,
    pub provisioning_profile: Option<String>,
    pub device_identifier: Option<String>,
    pub app: Option<String>,
    pub org: Option<String>,
    /// `--extension-profile=<bundle_id_suffix>:<profile>`, as (suffix, profile) pairs.
    pub extension_profiles: Vec<(String, String)>,
}

pub fn run_on_device(
    apple_args: AppleArgs,
    args: &[String],
    apple_target: AppleTarget,
) -> Result<(), String> {
    let cwd = std::env::current_dir().unwrap();
    // lets parse the inputs
    let parsed = parse_profiles()?;

    let (Some(profile_arg), Some(_), Some(device_arg)) = (
        apple_args.provisioning_profile.as_deref(),
        apple_args.signing_identity.as_deref(),
        apple_args.device_identifier.as_deref(),
    ) else {
        // lets list the provisioning profiles.
        println!("Error: missing provisioning profile, signing idenity or device identifier");
        parsed.println();
        return Err("please provide missing arguments BEFORE run-device".into());
    };
    let provision = parsed.find_profile(profile_arg)?;
    let Some(org) = apple_args.org.as_deref() else {
        return Err("Please set --org=org before run-device.".to_string());
    };

    let build_crate = get_build_crate_from_args(args)?;
    let config = BundleConfig::load(&cwd, build_crate, apple_target.os())?;
    let app = apple_args.app.clone().unwrap_or_else(|| config.app_bin.clone());
    let bundle_id = format!("{org}.{app}");

    let cert = parsed
        .cert(apple_args.signing_identity.as_ref().unwrap())
        .expect("cannot find signing certificate");
    // A name instead of a SHA-1 can't be matched against profiles' certificates.
    let cert_sha1 = (cert.len() == 40 && cert.bytes().all(|b| b.is_ascii_hexdigit())).then_some(cert);
    let devices: Vec<&str> = device_arg
        .split(',')
        .map(|device| parsed.device(device))
        .collect::<Result<_, _>>()?;

    // Check what every signature will contain before spending time on the build.
    let app_entitlements = entitlements::for_device(
        "the app",
        &bundle_id,
        config.entitlements.as_ref(),
        &provision,
        "Pass a profile for it with --profile.",
    )?;
    for (suffix, _) in &apple_args.extension_profiles {
        if !config.extensions.iter().any(|ext| &ext.bundle_id_suffix == suffix) {
            return Err(format!(
                "--extension-profile names `{suffix}`, but no extension has that bundle_id_suffix"
            ));
        }
    }
    let now = utc_now_iso8601();
    let mut signed_extensions = Vec::new();
    for ext in &config.extensions {
        let ext_bundle_id = ext.bundle_id(&bundle_id);
        let chosen = apple_args
            .extension_profiles
            .iter()
            .find(|(suffix, _)| suffix == &ext.bundle_id_suffix);
        let (profile, passed_over) = match chosen {
            Some((_, profile)) => (parsed.find_profile(profile)?, Vec::new()),
            None => {
                let (profile, passed_over) = select_profile(
                    &parsed.profiles,
                    &provision,
                    &ext_bundle_id,
                    cert_sha1,
                    &devices,
                    &now,
                )?;
                (profile.clone(), passed_over)
            }
        };
        // A wildcard profile can't grant most capabilities, so tell why the extension's own wasn't used.
        let why_wildcard = (!passed_over.is_empty()).then(|| {
            format!(
                "The wildcard profile \"{}\" was picked for {ext_bundle_id} because the ones for exactly that bundle id can't sign it:\n{}",
                profile.name,
                passed_over.join("\n")
            )
        });
        let ext_entitlements = entitlements::for_device(
            &format!("the extension {}", ext.name),
            &ext_bundle_id,
            ext.entitlements.as_ref(),
            &profile,
            &format!(
                "Pass a profile for it with --extension-profile={}:<profile>.",
                ext.bundle_id_suffix
            ),
        )
        .map_err(|e| match &why_wildcard {
            Some(why) => format!("{e}\n{why}"),
            None => e,
        })?;
        if let Some(why) = &why_wildcard {
            println!("{why}");
        }
        signed_extensions.push((ext, profile, ext_entitlements));
    }

    let result = build(apple_args.stable, org, &app, args, apple_target, &config)?;

    let dst_provision = result.app_dir.join("embedded.mobileprovision");
    cp(&provision.path, &dst_provision, false)?;

    copy_resources(
        &result.app_dir,
        build_crate,
        &result.build_dir,
        apple_target,
        &result.font_manifest,
    )?;

    // Extensions are nested code: each is signed, with its own profile, before the app seals them.
    let signing_dir = result.app_dir.parent().unwrap_or(&result.app_dir);
    for (ext, profile, ext_entitlements) in &signed_extensions {
        let appex_dir = ext.appex_dir(&result.app_dir);
        cp(&profile.path, &appex_dir.join("embedded.mobileprovision"), false)?;
        let entitlements_file = signing_dir.join(format!("{}.appex.xcent", ext.name));
        entitlements::write(&entitlements_file, ext_entitlements)?;
        println!(
            "Signing the extension {} with the profile \"{}\" ({}): {}",
            ext.name,
            profile.name,
            profile.uuid,
            entitlements::summary(ext_entitlements)
        );
        codesign(&cwd, cert, Some(&entitlements_file), &appex_dir)?;
    }

    let entitlements_file = signing_dir.join(format!("{build_crate}.app.xcent"));
    entitlements::write(&entitlements_file, &app_entitlements)?;
    println!(
        "Signing the app with the profile \"{}\" ({}): {}",
        provision.name,
        provision.uuid,
        entitlements::summary(&app_entitlements)
    );
    codesign(&cwd, cert, None, &result.dst_bin)?;
    codesign(&cwd, cert, Some(&entitlements_file), &result.app_dir)?;
    let app_dir = result.app_dir.into_os_string().into_string().unwrap();

    for &device_identifier in &devices {
        // Try devicectl first, fall back to ios-deploy for older iOS (< 17)
        let devicectl_result = shell_env_cap(
            &[],
            &cwd,
            "xcrun",
            &[
                "devicectl",
                "device",
                "install",
                "app",
                "--device",
                device_identifier,
                &app_dir,
            ],
        );

        match devicectl_result {
            Ok(answer) => {
                // Parse the bundleID from the installation output and launch the app
                let mut bundle_id = None;
                for line in answer.split("\n") {
                    if let Some(idx) = line.find("bundleID:") {
                        bundle_id = Some(line[idx + "bundleID:".len()..].trim().to_string());
                        break;
                    }
                }

                if let Some(bundle_id) = bundle_id {
                    shell_env(
                        &[],
                        &cwd,
                        "xcrun",
                        &[
                            "devicectl",
                            "device",
                            "process",
                            "launch",
                            "--device",
                            device_identifier,
                            &bundle_id,
                        ],
                    )?;
                } else {
                    return Err(format!("Failed to find bundleID in installation output"));
                }
            }
            Err(_) => {
                // devicectl failed (device too old or unavailable), try ios-deploy
                println!("devicectl failed, falling back to ios-deploy...");
                // ios-deploy --justlaunch exits non-zero (253) when device debug
                // symbols are missing, but the app is still installed and launched.
                // Use shell_env_route to show progress output directly.
                let result = shell_env_cap(
                    &[],
                    &cwd,
                    "ios-deploy",
                    &[
                        "--bundle",
                        &app_dir,
                        "--id",
                        device_identifier,
                        "--justlaunch",
                    ],
                );
                if let Err(e) = &result {
                    if !e.contains("Unable to locate DeviceSupport") {
                        return Err(e.clone());
                    }
                    // Missing debug symbols is non-fatal — app was installed and launched
                    println!(
                        "App installed and launched (debug symbols unavailable on this device)."
                    );
                }
            }
        }
    }

    Ok(())
}
