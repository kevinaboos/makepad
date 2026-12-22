use crate::apple::AppleTarget;
use crate::makepad_shell::*;
use crate::utils::run_command;
use std::process::Command;

/// The SDK and Xcode that build an app. Xcode writes them into the Info.plist of every app and
/// extension it builds, and App Store Connect uses them to tell what built an upload.
pub struct BuildTools {
    /// Like `iPhoneOS`.
    pub platform: &'static str,
    /// Like `iphoneos`.
    pub sdk: &'static str,
    /// Like `27.2`.
    pub sdk_version: String,
    /// Like `24B8118`.
    pub sdk_build: String,
    /// Like `2720`, for Xcode 27.2.
    pub xcode: String,
    /// Like `27B52`.
    pub xcode_build: String,
}

impl BuildTools {
    /// What the selected Xcode (by `xcode-select` or `DEVELOPER_DIR`) builds `target` with.
    pub fn selected(target: AppleTarget) -> Result<Self, String> {
        let (platform, sdk) = target.platform_names();
        let ask = |program: &str, args: &[&str]| {
            run_command(Command::new(program).args(args))
                .map(|answer| answer.trim().to_string())
                .map_err(|e| format!("Cannot get the versions of Xcode and its {sdk} SDK: {e}"))
        };
        let answer = ask("xcodebuild", &["-version"])?;
        let (xcode, xcode_build) = parse_xcode_version(&answer)
            .ok_or_else(|| format!("Cannot read the version of Xcode in: {answer}"))?;
        Ok(Self {
            platform,
            sdk,
            sdk_version: ask("xcrun", &["--sdk", sdk, "--show-sdk-version"])?,
            sdk_build: ask("xcrun", &["--sdk", sdk, "--show-sdk-build-version"])?,
            xcode,
            xcode_build,
        })
    }

    /// The Info.plist keys that say what built the app, as Xcode writes them.
    pub fn plist_keys(&self) -> String {
        let Self { platform, sdk, sdk_version, sdk_build, xcode, xcode_build } = self;
        format!(
            r#"<key>CFBundleSupportedPlatforms</key>
                <array>
                    <string>{platform}</string>
                </array>
                <key>DTCompiler</key>
                <string>com.apple.compilers.llvm.clang.1_0</string>
                <key>DTPlatformBuild</key>
                <string>{sdk_build}</string>
                <key>DTPlatformName</key>
                <string>{sdk}</string>
                <key>DTPlatformVersion</key>
                <string>{sdk_version}</string>
                <key>DTSDKBuild</key>
                <string>{sdk_build}</string>
                <key>DTSDKName</key>
                <string>{sdk}{sdk_version}</string>
                <key>DTXcode</key>
                <string>{xcode}</string>
                <key>DTXcodeBuild</key>
                <string>{xcode_build}</string>"#
        )
    }
}

/// Reads "Xcode 27.2" and "Build version 27B52" as `2720` and `27B52`: `DTXcode` has two digits
/// for the major version, then one each for the minor and patch versions.
fn parse_xcode_version(answer: &str) -> Option<(String, String)> {
    let value = |label| answer.lines().find_map(|line| line.strip_prefix(label));
    let mut numbers = value("Xcode ")?.split('.').map(|number| number.trim().parse::<u32>().ok());
    let major = numbers.next()??;
    let minor = numbers.next().unwrap_or(Some(0))?;
    let patch = numbers.next().unwrap_or(Some(0))?;
    Some((format!("{major:02}{minor}{patch}"), value("Build version ")?.trim().to_string()))
}

pub fn rustup_toolchain_install(
    apple_targets: &[AppleTarget],
    prefer_stable: bool,
) -> Result<(), String> {
    println!("[Begin] Installing Rust toolchains for Apple devices");
    let cwd = std::env::current_dir().unwrap();

    for target in apple_targets {
        // Each target picks its own channel: iOS -> stable (unless --nightly),
        // tvOS -> always nightly (needs `-Z build-std`). Only install the
        // channel if it's genuinely missing — never force-update it.
        let channel = target.rust_channel(prefer_stable);
        crate::utils::ensure_rust_toolchain_installed(channel)?;

        if target.needs_build_std() {
            // tier-3 target (tvOS): no prebuilt std. `-Z build-std` compiles
            // std from source at build time, which needs the `rust-src`
            // component rather than a `rustup target add`.
            shell_env(
                &[],
                &cwd,
                "rustup",
                &["component", "add", "rust-src", "--toolchain", channel],
            )?;
        } else {
            // tier-2 target (iOS): prebuilt std fetched via `rustup target add`.
            shell_env(
                &[],
                &cwd,
                "rustup",
                &["target", "add", target.toolchain(), "--toolchain", channel],
            )?;
        }
    }
    /*
    let cwd = std::env::current_dir().unwrap();
    let ios_deploy_dir = cwd.join(format!("{}/ios-deploy", env!("CARGO_MANIFEST_DIR")));

    shell_env_cap(&[],&ios_deploy_dir, "xcodebuild", &[
        "-quiet",
        "-target",
        "ios-deploy",
    ]) ?;
    */
    println!("[Finished] Apple Rust toolchains installed");
    Ok(())
}
