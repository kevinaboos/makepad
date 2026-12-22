use super::AndroidTarget;
use crate::utils::{get_linked_packages, is_plain_name, print_merge_summary};
use std::collections::{BTreeMap, BTreeSet};

/// The `[package.metadata]` table a crate declares its Android manifest entries in. Crates name the
/// components they need by role rather than makepad class, so other toolkits' build tools can read it.
const METADATA_TABLE: &str = "android-manifest";

/// The keys of `METADATA_TABLE`, each a list of strings.
const METADATA_KEYS: [&str; 8] = [
    "uses-permissions",
    "toolkit-components",
    "exported-receiver-actions",
    "bind-service-actions",
    "query-intent-actions",
    "query-packages",
    "deep-links",
    "app-links",
];

/// The keys whose entries are URL patterns rather than names.
const LINK_KEYS: [&str; 2] = ["deep-links", "app-links"];

/// The elements whose `android:name` is a class Android instantiates.
const COMPONENT_ELEMENTS: [&str; 6] = [
    "application",
    "activity",
    "service",
    "receiver",
    "provider",
    "instrumentation",
];

const PERMISSION_ELEMENTS: [&str; 2] = ["uses-permission", "uses-permission-sdk-23"];

/// The actions a component's intent filter lists.
enum IntentFilter {
    /// It has no intent filter.
    None,
    /// Always these.
    Fixed(&'static [&'static str]),
    /// The ones crates list under this key of `METADATA_TABLE`.
    FromKey(&'static str),
}

/// A component this cargo-makepad ships, under the role a crate asks for it by.
pub struct ToolkitComponent {
    role: &'static str,
    element: &'static str,
    class: &'static str,
    is_exported: bool,
    /// Attributes besides the name and `android:exported`.
    attributes: &'static str,
    intent_filter: IntentFilter,
}

/// The unexported ones have no intent filter, so only explicit intents from the app itself reach
/// them. The exported ones are for other apps, and each takes only the actions in its filter.
static TOOLKIT_COMPONENTS: [ToolkitComponent; 7] = [
    ToolkitComponent {
        role: "intent-receiver",
        element: "receiver",
        class: "dev.makepad.android.MakepadReceiver",
        is_exported: false,
        attributes: "",
        intent_filter: IntentFilter::None,
    },
    ToolkitComponent {
        role: "intent-activity",
        element: "activity",
        class: "dev.makepad.android.MakepadIntentActivity",
        is_exported: false,
        attributes: r#" android:noHistory="true" android:excludeFromRecents="true" android:theme="@android:style/Theme.NoDisplay""#,
        intent_filter: IntentFilter::None,
    },
    ToolkitComponent {
        role: "keep-alive-service",
        element: "service",
        class: "dev.makepad.android.MakepadKeepAliveService",
        is_exported: false,
        attributes: "",
        intent_filter: IntentFilter::None,
    },
    ToolkitComponent {
        role: "job-service",
        element: "service",
        class: "dev.makepad.android.MakepadJobService",
        is_exported: false,
        attributes: r#" android:permission="android.permission.BIND_JOB_SERVICE""#,
        intent_filter: IntentFilter::None,
    },
    ToolkitComponent {
        role: "exported-intent-receiver",
        element: "receiver",
        class: "dev.makepad.android.MakepadExportedReceiver",
        is_exported: true,
        attributes: "",
        intent_filter: IntentFilter::FromKey("exported-receiver-actions"),
    },
    ToolkitComponent {
        role: "cloud-messaging-receiver",
        element: "receiver",
        class: "dev.makepad.android.MakepadCloudMessagingReceiver",
        is_exported: true,
        // Only Google Play services holds this permission.
        attributes: r#" android:permission="com.google.android.c2dm.permission.SEND""#,
        intent_filter: IntentFilter::Fixed(&[
            "com.google.android.c2dm.intent.RECEIVE",
            "com.google.android.c2dm.intent.REGISTRATION",
        ]),
    },
    ToolkitComponent {
        role: "bind-service",
        element: "service",
        class: "dev.makepad.android.MakepadBindService",
        is_exported: true,
        attributes: "",
        intent_filter: IntentFilter::FromKey("bind-service-actions"),
    },
];

/// One package's `[package.metadata.android-manifest]`.
pub struct ManifestRequest {
    package: String,
    uses_permissions: Vec<String>,
    toolkit_components: Vec<&'static ToolkitComponent>,
    /// The intent filter actions it lists, by the key it lists them under.
    filter_actions: BTreeMap<&'static str, Vec<String>>,
    query_intent_actions: Vec<String>,
    query_packages: Vec<String>,
    /// The URLs whose `ACTION_VIEW` intents the app's main activity takes, verified (App Links)
    /// or not.
    links: Vec<Link>,
}

/// A URL pattern that the app's main activity takes `ACTION_VIEW` intents for: a scheme, or a
/// scheme and host, with an optional path prefix. Each gets an intent filter of its own, since one
/// filter's `<data>` elements would combine into more URLs than were asked for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Link {
    scheme: String,
    host: Option<String>,
    path_prefix: Option<String>,
    /// Whether Android verifies the host against its `assetlinks.json` (`android:autoVerify`).
    is_verified: bool,
}

impl Link {
    /// Parses `pattern` from `key`, e.g. `myapp:`, `https://example.org` or
    /// `https://*.example.org/share`.
    fn parse(pattern: &str, key: &str) -> Result<Self, String> {
        let is_verified = key == "app-links";
        let invalid = |why: &str| format!("`{pattern}` under `{key}` {why}");
        let (scheme, rest) = pattern
            .split_once(':')
            .ok_or_else(|| invalid("has no scheme, like `myapp:` or `https://example.org`"))?;
        let is_valid_scheme = scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if !is_valid_scheme {
            return Err(invalid("has an invalid scheme"));
        }
        // Android matches schemes and hosts in lowercase only.
        let scheme = scheme.to_ascii_lowercase();
        let (host, path_prefix) = match rest.strip_prefix("//") {
            None if rest.is_empty() => (None, None),
            None => return Err(invalid("has more than a scheme, but no `//` before its host")),
            Some(authority_and_path) => {
                let (host, path) = match authority_and_path.find('/') {
                    Some(slash) => authority_and_path.split_at(slash),
                    None => (authority_and_path, ""),
                };
                let host_name = host.strip_prefix("*.").unwrap_or(host);
                let is_valid_host = !host_name.is_empty()
                    && host_name.split('.').all(|label| {
                        !label.is_empty()
                            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                    });
                if !is_valid_host {
                    return Err(invalid("has an invalid host (no port, user or IP address)"));
                }
                let is_valid_path = path.chars().all(|c| {
                    c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '<' | '>' | '&' | '?' | '#' | '*')
                });
                if !is_valid_path {
                    return Err(invalid("has a path with characters a path prefix can't have"));
                }
                let path_prefix = (!path.is_empty() && path != "/").then(|| path.to_string());
                (Some(host.to_ascii_lowercase()), path_prefix)
            }
        };
        let is_web = matches!(scheme.as_str(), "http" | "https");
        if is_web && host.is_none() {
            return Err(invalid("would take every web link: give it a host"));
        }
        if is_verified && !is_web {
            return Err(invalid("isn't a web address, which only `deep-links` takes"));
        }
        Ok(Self { scheme, host, path_prefix, is_verified })
    }

    /// Its intent filter, each line nested one more `unit` deep.
    fn build_intent_filter_lines(&self, unit: &str) -> Vec<String> {
        let auto_verify = if self.is_verified { r#" android:autoVerify="true""# } else { "" };
        let mut data = format!(r#"<data android:scheme="{}""#, self.scheme);
        if let Some(host) = &self.host {
            data.push_str(&format!(r#" android:host="{host}""#));
        }
        if let Some(path_prefix) = &self.path_prefix {
            data.push_str(&format!(r#" android:pathPrefix="{path_prefix}""#));
        }
        data.push_str(" />");
        vec![
            format!("<intent-filter{auto_verify}>"),
            format!(r#"{unit}<action android:name="android.intent.action.VIEW" />"#),
            format!(r#"{unit}<category android:name="android.intent.category.DEFAULT" />"#),
            format!(r#"{unit}<category android:name="android.intent.category.BROWSABLE" />"#),
            format!("{unit}{data}"),
            "</intent-filter>".to_string(),
        ]
    }
}

impl ManifestRequest {
    /// Whether it asks for `component` or lists actions for its intent filter.
    fn is_for(&self, component: &ToolkitComponent) -> bool {
        self.toolkit_components.iter().any(|c| c.role == component.role)
            || matches!(component.intent_filter, IntentFilter::FromKey(key) if self.filter_actions.contains_key(key))
    }
}

/// The `[package.metadata.android-manifest]` of every package the build links for any of
/// `android_targets`, since one manifest serves them all.
pub fn collect_manifest_requests(
    build_crate: &str,
    android_targets: &[AndroidTarget],
    cargo_args: &[String],
) -> Result<Vec<ManifestRequest>, String> {
    let targets: Vec<&str> = android_targets.iter().map(AndroidTarget::toolchain).collect();
    let mut requests = Vec::new();
    for package in get_linked_packages(build_crate, &targets, cargo_args)? {
        let Some(lists) = package.get_metadata_lists(METADATA_TABLE, METADATA_KEYS)? else {
            continue;
        };
        for (key, list) in METADATA_KEYS.iter().zip(&lists) {
            if *key == "toolkit-components" || LINK_KEYS.contains(key) {
                continue;
            }
            if let Some(name) = list.iter().find(|name| !is_plain_name(name)) {
                return Err(format!(
                    "`{}` lists `{name}` under `{key}` in [package.metadata.{METADATA_TABLE}], which isn't a valid name",
                    package.name
                ));
            }
        }
        let [uses_permissions, roles, exported_receiver_actions, bind_service_actions, query_intent_actions, query_packages, deep_links, app_links] =
            lists;
        let links = [("deep-links", deep_links), ("app-links", app_links)]
            .into_iter()
            .flat_map(|(key, patterns)| patterns.into_iter().map(move |pattern| (key, pattern)))
            .map(|(key, pattern)| {
                Link::parse(&pattern, key).map_err(|why| format!("`{}`'s [package.metadata.{METADATA_TABLE}]: {why}", package.name))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let toolkit_components = roles
            .iter()
            .map(|role| {
                TOOLKIT_COMPONENTS
                    .iter()
                    .find(|component| component.role == role)
                    .ok_or_else(|| {
                        let known: Vec<&str> =
                            TOOLKIT_COMPONENTS.iter().map(|component| component.role).collect();
                        format!(
                            "`{}` asks for the Android toolkit component `{role}`, which this cargo-makepad doesn't provide (known: {})",
                            package.name,
                            known.join(", ")
                        )
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let filter_actions: BTreeMap<&'static str, Vec<String>> = [
            ("exported-receiver-actions", exported_receiver_actions),
            ("bind-service-actions", bind_service_actions),
        ]
        .into_iter()
        .filter(|(_, actions)| !actions.is_empty())
        .collect();
        if !uses_permissions.is_empty()
            || !toolkit_components.is_empty()
            || !filter_actions.is_empty()
            || !query_intent_actions.is_empty()
            || !query_packages.is_empty()
            || !links.is_empty()
        {
            requests.push(ManifestRequest {
                package: package.name,
                uses_permissions,
                toolkit_components,
                filter_actions,
                query_intent_actions,
                query_packages,
                links,
            });
        }
    }
    check_filter_actions(&requests)?;
    Ok(requests)
}

/// Fails when a component whose intent filter crates fill is asked for without actions, or
/// gets actions without being asked for, counting every crate together.
fn check_filter_actions(requests: &[ManifestRequest]) -> Result<(), String> {
    for component in &TOOLKIT_COMPONENTS {
        let IntentFilter::FromKey(key) = component.intent_filter else {
            continue;
        };
        let join = |packages: Vec<&str>| {
            packages.iter().map(|package| format!("`{package}`")).collect::<Vec<_>>().join(", ")
        };
        let asking = join(requests
            .iter()
            .filter(|request| request.toolkit_components.iter().any(|c| c.role == component.role))
            .map(|request| request.package.as_str())
            .collect());
        let listing = join(requests
            .iter()
            .filter(|request| request.filter_actions.contains_key(key))
            .map(|request| request.package.as_str())
            .collect());
        if listing.is_empty() && !asking.is_empty() {
            return Err(format!(
                "the Android toolkit component `{}` (asked for by {asking}) needs the actions of its intent filter under `{key}`, but no crate lists any",
                component.role
            ));
        }
        if asking.is_empty() && !listing.is_empty() {
            return Err(format!(
                "`{key}` (listed by {listing}) is for the Android toolkit component `{}`, but no crate asks for it under `toolkit-components`",
                component.role
            ));
        }
    }
    Ok(())
}

/// Adds what `requests` ask for and `manifest` doesn't declare yet: permissions and then queries
/// right before `<application>`, components at its end, each block under a comment naming who
/// asked for it.
pub fn merge_manifest_requests(
    manifest: &str,
    requests: &[ManifestRequest],
) -> Result<String, String> {
    if requests.is_empty() {
        return Ok(manifest.to_string());
    }
    let tags = scan_tags(manifest);
    let find_declaration = |elements: &[&str], name: &str| {
        tags.iter().position(|tag| {
            !tag.is_end
                && elements.contains(&tag.name)
                && tag.get_attribute("android:name") == Some(name)
        })
    };

    let mut permissions = BTreeMap::<&str, BTreeSet<&str>>::new();
    for request in requests {
        for permission in &request.uses_permissions {
            if find_declaration(&PERMISSION_ELEMENTS, permission).is_none() {
                permissions.entry(permission.as_str()).or_default().insert(request.package.as_str());
            }
        }
    }
    let mut components = Vec::new();
    for component in &TOOLKIT_COMPONENTS {
        let packages: BTreeSet<&str> = requests
            .iter()
            .filter(|request| request.is_for(component))
            .map(|request| request.package.as_str())
            .collect();
        if packages.is_empty() {
            continue;
        }
        let actions: BTreeSet<&str> = match component.intent_filter {
            IntentFilter::None => BTreeSet::new(),
            IntentFilter::Fixed(actions) => actions.iter().copied().collect(),
            IntentFilter::FromKey(key) => requests
                .iter()
                .filter_map(|request| request.filter_actions.get(key))
                .flatten()
                .map(String::as_str)
                .collect(),
        };
        if let Some(declaration) = find_declaration(&COMPONENT_ELEMENTS, component.class) {
            // The manifest's own declaration wins, but crates rely on the actions they asked for.
            let declared = get_child_actions(&tags, declaration);
            let missing: Vec<&str> =
                actions.iter().copied().filter(|action| !declared.contains(action)).collect();
            if !missing.is_empty() {
                eprintln!(
                    "warning: the Android manifest declares {} itself, so cargo-makepad doesn't add the intent filter actions {} for {}",
                    component.class,
                    missing.join(", "),
                    packages.iter().map(|package| format!("`{package}`")).collect::<Vec<_>>().join(", ")
                );
            }
            continue;
        }
        components.push((component, packages, actions));
    }
    let declared_queries = get_declared_queries(&tags);
    let mut query_actions = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut query_packages = BTreeMap::<&str, BTreeSet<&str>>::new();
    for request in requests {
        for action in &request.query_intent_actions {
            if !declared_queries.actions.contains(action.as_str()) {
                query_actions.entry(action.as_str()).or_default().insert(request.package.as_str());
            }
        }
        for package in &request.query_packages {
            if !declared_queries.packages.contains(package.as_str()) {
                query_packages.entry(package.as_str()).or_default().insert(request.package.as_str());
            }
        }
    }

    // The URLs that the main activity doesn't take yet, and who asked for each.
    let main_activity = find_main_activity(&tags);
    let declared_links = main_activity.map(|start| get_declared_links(&tags, start)).unwrap_or_default();
    let mut links = BTreeMap::<&Link, BTreeSet<&str>>::new();
    for request in requests {
        for link in &request.links {
            let key = (link.scheme.as_str(), link.host.as_deref(), link.path_prefix.as_deref());
            if !declared_links.contains(&key) {
                links.entry(link).or_default().insert(request.package.as_str());
            }
        }
    }

    let asking: BTreeSet<&str> = requests.iter().map(|request| request.package.as_str()).collect();
    let added = [
        (permissions.len(), "permission"),
        (components.len(), "component"),
        (links.len(), "deep link"),
        (query_actions.len(), "queried intent"),
        (query_packages.len(), "queried package"),
    ];
    if added.iter().all(|(count, _)| *count == 0) {
        print_merge_summary("Android manifest", &added, &BTreeSet::new(), &asking);
        return Ok(manifest.to_string());
    }
    let Some(application) = tags.iter().find(|tag| tag.name == "application" && !tag.is_end) else {
        return Err(format!(
            "the Android manifest has no <application>, so cargo-makepad can't add the entries from {}",
            asking.iter().copied().collect::<Vec<_>>().join(", ")
        ));
    };
    let application_end = tags.iter().rev().find(|tag| tag.name == "application" && tag.is_end);
    // One level deeper than `</application>`, as deep as the line above it if that's deeper.
    let nesting = match application_end {
        Some(end) if !application.is_empty => get_indent_before(manifest, end.start).map_or("", |indent| {
            let line_start = end.start - indent.len();
            manifest[..line_start]
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(|line| &line[..line.len() - line.trim_start().len()])
                .and_then(|above| above.strip_prefix(indent))
                .filter(|deeper| !deeper.is_empty())
                .unwrap_or("    ")
        }),
        _ => "    ",
    };
    // What nests an element in the ones we add.
    let unit = if nesting.is_empty() { "    " } else { nesting };

    // Components go in after the spot of the permissions and queries, so adding them first keeps
    // that offset valid.
    let mut merged = manifest.to_string();
    let mut added_for = BTreeSet::new();
    if !components.is_empty() {
        let packages: BTreeSet<&str> =
            components.iter().flat_map(|(_, packages, _)| packages.iter().copied()).collect();
        let mut lines = vec![build_added_by_comment(&packages)];
        for (component, _, actions) in &components {
            lines.extend(build_component_lines(component, actions, unit));
        }
        added_for.extend(packages);
        if application.is_empty {
            // `<application ... />` has nowhere to put children, so it turns into a start and end tag.
            let indent = get_indent_before(manifest, application.start).unwrap_or("");
            let mut element = String::from(">\n");
            for line in &lines {
                element.push_str(&format!("{indent}    {line}\n"));
            }
            element.push_str(&format!("{indent}</application>"));
            let attributes_end = manifest[..application.end - 2].trim_end().len();
            merged.replace_range(attributes_end..application.end, &element);
        } else {
            let Some(end) = application_end else {
                return Err("the Android manifest's <application> is never closed".to_string());
            };
            insert_lines(&mut merged, end.start, nesting, &lines);
        }
    }
    // The deep links' intent filters go at the end of the main activity, which comes before the
    // components' spot and after that of the queries and permissions.
    if !links.is_empty() {
        let packages: BTreeSet<&str> = links.values().flatten().copied().collect();
        let listing = packages.iter().map(|package| format!("`{package}`")).collect::<Vec<_>>().join(", ");
        let Some(activity) = main_activity else {
            return Err(format!(
                "the Android manifest has no activity that the launcher starts, so cargo-makepad can't add the deep links of {listing}"
            ));
        };
        let activity_end = tags[activity + 1..]
            .iter()
            .find(|tag| tag.is_end && tag.name == "activity")
            .filter(|_| !tags[activity].is_empty);
        let Some(activity_end) = activity_end else {
            return Err(format!(
                "the Android manifest's main activity has no end tag, so cargo-makepad can't add the deep links of {listing}"
            ));
        };
        let mut lines = vec![build_added_by_comment(&packages)];
        for link in links.keys() {
            lines.extend(link.build_intent_filter_lines(unit));
        }
        added_for.extend(packages);
        insert_lines(&mut merged, activity_end.start, unit, &lines);
    }
    // A manifest may have several `<queries>`, so ours is a new one. It goes in right before
    // `<application>`, and the permissions then go in before it.
    if !query_actions.is_empty() || !query_packages.is_empty() {
        let packages: BTreeSet<&str> =
            query_actions.values().chain(query_packages.values()).flatten().copied().collect();
        let mut lines = vec![build_added_by_comment(&packages), "<queries>".to_string()];
        for action in query_actions.keys() {
            lines.push(format!("{unit}<intent>"));
            lines.push(format!(r#"{unit}{unit}<action android:name="{action}" />"#));
            lines.push(format!("{unit}</intent>"));
        }
        lines.extend(
            query_packages
                .keys()
                .map(|package| format!(r#"{unit}<package android:name="{package}" />"#)),
        );
        lines.push("</queries>".to_string());
        added_for.extend(packages);
        insert_lines(&mut merged, application.start, "", &lines);
    }
    if !permissions.is_empty() {
        let packages: BTreeSet<&str> = permissions.values().flatten().copied().collect();
        let mut lines = vec![build_added_by_comment(&packages)];
        lines.extend(
            permissions
                .keys()
                .map(|permission| format!(r#"<uses-permission android:name="{permission}" />"#)),
        );
        added_for.extend(packages);
        insert_lines(&mut merged, application.start, "", &lines);
    }

    print_merge_summary("Android manifest", &added, &added_for, &asking);
    Ok(merged)
}

/// The index in `tags` of the start tag of the activity that the launcher starts: the first one
/// with an intent filter for `android.intent.action.MAIN`.
fn find_main_activity(tags: &[Tag<'_>]) -> Option<usize> {
    let mut activity = None;
    for (index, tag) in tags.iter().enumerate() {
        match (tag.name, tag.is_end) {
            ("activity", false) if !tag.is_empty => activity = Some(index),
            ("activity", true) => activity = None,
            ("action", false) if tag.get_attribute("android:name") == Some("android.intent.action.MAIN") => {
                if activity.is_some() {
                    return activity;
                }
            }
            _ => {}
        }
    }
    None
}

/// The scheme, host and path prefix of each `<data>` in the `ACTION_VIEW` intent filters of the
/// activity that starts at `tags[start]`, in lowercase as Android matches them.
fn get_declared_links<'a>(tags: &[Tag<'a>], start: usize) -> BTreeSet<(&'a str, Option<&'a str>, Option<&'a str>)> {
    let mut declared = BTreeSet::new();
    let mut filter_data = Vec::new();
    let mut is_view_filter = false;
    for tag in tags[start + 1..].iter().take_while(|tag| !(tag.is_end && tag.name == "activity")) {
        match (tag.name, tag.is_end) {
            ("intent-filter", false) => {
                filter_data.clear();
                is_view_filter = false;
            }
            ("action", false) => {
                is_view_filter |= tag.get_attribute("android:name") == Some("android.intent.action.VIEW");
            }
            ("data", false) => filter_data.push(tag),
            ("intent-filter", true) if is_view_filter => {
                for data in filter_data.drain(..) {
                    if let Some(scheme) = data.get_attribute("android:scheme") {
                        declared.insert((
                            scheme,
                            data.get_attribute("android:host"),
                            data.get_attribute("android:pathPrefix"),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    declared
}

/// `component`'s element, on one line or, with an intent filter of `actions`, on several, each
/// nested one more `unit` deep.
fn build_component_lines(component: &ToolkitComponent, actions: &BTreeSet<&str>, unit: &str) -> Vec<String> {
    let start_tag = format!(
        r#"<{} android:name="{}" android:exported="{}"{}"#,
        component.element, component.class, component.is_exported, component.attributes
    );
    if actions.is_empty() {
        return vec![format!("{start_tag} />")];
    }
    let mut lines = vec![format!("{start_tag}>"), format!("{unit}<intent-filter>")];
    lines.extend(actions.iter().map(|action| format!(r#"{unit}{unit}<action android:name="{action}" />"#)));
    lines.push(format!("{unit}</intent-filter>"));
    lines.push(format!("</{}>", component.element));
    lines
}

/// The `android:name`s of the `<action>`s inside the element that starts at `tags[start]`.
fn get_child_actions<'a>(tags: &[Tag<'a>], start: usize) -> BTreeSet<&'a str> {
    let element = &tags[start];
    if element.is_empty {
        return BTreeSet::new();
    }
    tags[start + 1..]
        .iter()
        .take_while(|tag| !(tag.is_end && tag.name == element.name))
        .filter(|tag| !tag.is_end && tag.name == "action")
        .filter_map(|tag| tag.get_attribute("android:name"))
        .collect()
}

/// What a manifest's `<queries>` already make visible.
#[derive(Default)]
struct DeclaredQueries<'a> {
    /// The actions of the `<intent>`s that have nothing besides their action.
    actions: BTreeSet<&'a str>,
    packages: BTreeSet<&'a str>,
}

fn get_declared_queries<'a>(tags: &[Tag<'a>]) -> DeclaredQueries<'a> {
    let mut declared = DeclaredQueries::default();
    let mut is_in_queries = false;
    // The start tags inside the `<intent>` we're in.
    let mut intent_children: Option<Vec<&Tag<'a>>> = None;
    for tag in tags {
        match (tag.name, tag.is_end) {
            ("queries", false) => is_in_queries = !tag.is_empty,
            ("queries", true) => is_in_queries = false,
            _ if !is_in_queries => {}
            ("intent", false) => intent_children = (!tag.is_empty).then(Vec::new),
            ("intent", true) => {
                if let Some([only_child]) = intent_children.take().as_deref() {
                    if only_child.name == "action" {
                        declared.actions.extend(only_child.get_attribute("android:name"));
                    }
                }
            }
            (_, false) => match intent_children.as_mut() {
                Some(children) => children.push(tag),
                None if tag.name == "package" => {
                    declared.packages.extend(tag.get_attribute("android:name"));
                }
                None => {}
            },
            (_, true) => {}
        }
    }
    declared
}

/// Fails when `manifest` names a class in makepad's Java package that isn't in `shipped_classes`.
pub fn check_makepad_classes(manifest: &str, shipped_classes: &[&str]) -> Result<(), String> {
    for tag in scan_tags(manifest) {
        if tag.is_end || !COMPONENT_ELEMENTS.contains(&tag.name) {
            continue;
        }
        let Some(class) = tag
            .get_attribute("android:name")
            .and_then(|name| name.strip_prefix("dev.makepad.android."))
        else {
            continue;
        };
        // A nested class ships in its outer class's file.
        let outer_class = class.split('$').next().unwrap_or(class);
        if !shipped_classes.contains(&outer_class) {
            return Err(format!(
                "the Android manifest names dev.makepad.android.{class}, which this cargo-makepad doesn't ship; build with the cargo-makepad from the makepad revision the app depends on"
            ));
        }
    }
    Ok(())
}

fn build_added_by_comment(packages: &BTreeSet<&str>) -> String {
    let packages = packages.iter().copied().collect::<Vec<_>>().join(", ");
    // An XML comment can't hold `--`.
    format!("<!-- Added by cargo-makepad for {} -->", packages.replace("--", "- "))
}

/// The whitespace its line has before `pos`, or `None` if other text comes first.
fn get_indent_before(text: &str, pos: usize) -> Option<&str> {
    let line_start = text[..pos].rfind('\n').map_or(0, |newline| newline + 1);
    let indent = &text[line_start..pos];
    indent.chars().all(char::is_whitespace).then_some(indent)
}

/// Inserts `lines` before `pos`, each on its own line, indented like `pos`'s line plus `nesting`.
fn insert_lines(text: &mut String, pos: usize, nesting: &str, lines: &[String]) {
    let (indent, mut block) = match get_indent_before(text, pos) {
        Some(indent) => (indent.to_string(), String::new()),
        None => (String::new(), String::from("\n")),
    };
    for line in lines {
        block.push_str(&format!("{nesting}{line}\n{indent}"));
    }
    text.insert_str(pos, &block);
}

/// A start or end tag of an XML document.
struct Tag<'a> {
    name: &'a str,
    /// The byte offsets of its `<` and of what follows its `>`.
    start: usize,
    end: usize,
    is_end: bool,
    /// `<name ... />`, which has no end tag.
    is_empty: bool,
    attributes: Vec<(&'a str, &'a str)>,
}

impl<'a> Tag<'a> {
    fn get_attribute(&self, name: &str) -> Option<&'a str> {
        self.attributes.iter().find(|(key, _)| *key == name).map(|(_, value)| *value)
    }
}

/// Every start and end tag in `xml`, skipping comments, CDATA, declarations and processing
/// instructions. It's lenient with malformed markup, since aapt reports that far better.
fn scan_tags(xml: &str) -> Vec<Tag<'_>> {
    let bytes = xml.as_bytes();
    let skip_whitespace = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    let mut tags = Vec::new();
    let mut pos = 0;
    while let Some(offset) = xml[pos..].find('<') {
        let start = pos + offset;
        let rest = &xml[start..];
        let skipped = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>"), ("<!", ">")]
            .into_iter()
            .find(|(open, _)| rest.starts_with(open));
        if let Some((open, close)) = skipped {
            let Some(close_offset) = rest[open.len()..].find(close) else {
                break;
            };
            pos = start + open.len() + close_offset + close.len();
            continue;
        }

        let is_end = rest.starts_with("</");
        let mut i = start + if is_end { 2 } else { 1 };
        let name_start = i;
        while bytes.get(i).is_some_and(|&b| !b.is_ascii_whitespace() && b != b'/' && b != b'>') {
            i += 1;
        }
        let name = &xml[name_start..i];
        let mut attributes = Vec::new();
        let mut is_empty = false;
        loop {
            i = skip_whitespace(i);
            match bytes.get(i) {
                None => return tags,
                Some(b'>') => {
                    i += 1;
                    break;
                }
                Some(b'/') if bytes.get(i + 1) == Some(&b'>') => {
                    is_empty = true;
                    i += 2;
                    break;
                }
                _ => {}
            }
            let key_start = i;
            while bytes
                .get(i)
                .is_some_and(|&b| !b.is_ascii_whitespace() && !matches!(b, b'=' | b'/' | b'>'))
            {
                i += 1;
            }
            let key = &xml[key_start..i];
            i = skip_whitespace(i);
            if key.is_empty() || bytes.get(i) != Some(&b'=') {
                // Not an attribute; step over a stray byte so the scan keeps moving.
                i += usize::from(key.is_empty());
                continue;
            }
            i = skip_whitespace(i + 1);
            let Some(&quote) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') else {
                continue;
            };
            let value_start = i + 1;
            let Some(value_len) = xml[value_start..].find(char::from(quote)) else {
                return tags;
            };
            attributes.push((key, &xml[value_start..value_start + value_len]));
            i = value_start + value_len + 1;
        }
        tags.push(Tag {
            name,
            start,
            end: i,
            is_end,
            is_empty,
            attributes,
        });
        pos = i;
    }
    tags
}
