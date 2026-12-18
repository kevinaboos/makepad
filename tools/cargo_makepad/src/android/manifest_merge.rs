use super::AndroidTarget;
use crate::utils::{get_linked_packages, is_plain_name, print_merge_summary};
use std::collections::{BTreeMap, BTreeSet};

/// The `[package.metadata]` table a crate declares its Android manifest entries in. Crates name the
/// components they need by role rather than makepad class, so other toolkits' build tools can read it.
const METADATA_TABLE: &str = "android-manifest";

/// The keys of `METADATA_TABLE`, each a list of strings.
const METADATA_KEYS: [&str; 6] = [
    "uses-permissions",
    "toolkit-components",
    "exported-receiver-actions",
    "bind-service-actions",
    "query-intent-actions",
    "query-packages",
];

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
            if *key == "toolkit-components" {
                continue;
            }
            if let Some(name) = list.iter().find(|name| !is_plain_name(name)) {
                return Err(format!(
                    "`{}` lists `{name}` under `{key}` in [package.metadata.{METADATA_TABLE}], which isn't a valid name",
                    package.name
                ));
            }
        }
        let [uses_permissions, roles, exported_receiver_actions, bind_service_actions, query_intent_actions, query_packages] =
            lists;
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
        {
            requests.push(ManifestRequest {
                package: package.name,
                uses_permissions,
                toolkit_components,
                filter_actions,
                query_intent_actions,
                query_packages,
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

    let asking: BTreeSet<&str> = requests.iter().map(|request| request.package.as_str()).collect();
    let added = [
        (permissions.len(), "permission"),
        (components.len(), "component"),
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
