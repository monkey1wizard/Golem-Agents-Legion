use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CargoTestTarget {
    pub(crate) package: String,
    pub(crate) kind: String,
    pub(crate) name: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CargoImpactGraph {
    pub(crate) inputs: BTreeMap<String, BTreeSet<CargoTestTarget>>,
    /// The targets that cargo tests.
    pub(crate) targets: BTreeSet<CargoTestTarget>,
    /// Every target with sources, also one that cargo does not test.
    pub(crate) source_targets: BTreeSet<CargoTestTarget>,
    pub(crate) target_roots: BTreeMap<CargoTestTarget, String>,
    /// The library targets that are procedural macros.
    pub(crate) proc_macro_targets: BTreeSet<CargoTestTarget>,
    pub(crate) reverse: BTreeMap<String, BTreeSet<String>>,
    lock_packages: BTreeMap<String, BTreeSet<String>>,
    unresolved_inputs: BTreeSet<String>,
    package_configuration: BTreeMap<String, String>,
    global_manifest: String,
    /// Manifest path of each workspace package.
    manifests: BTreeMap<String, String>,
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            value => result.push(value.as_os_str()),
        }
    }
    result
}

fn relative_input(root: &Path, path: &Path) -> Result<String, String> {
    normalize_path(path)
        .strip_prefix(root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .map_err(|_| {
            format!(
                "scope-gap: external input outside repository: {}",
                path.display()
            )
        })
}

/// The existing files that `mod <name>;` can name when it is written in `file`, as paths
/// relative to `root`. `file` is relative to `root` and `owns_directory` tells that `file` is a
/// crate root or a `#[path]`-loaded file, which resolve children from their own directory like
/// `mod.rs` does. With `path_attribute` only the file's own directory joined with that value is
/// tried. Otherwise the candidates are `<name>.rs` and `<name>/mod.rs`, in this order, in the
/// module directory. Every other file resolves children from the same-named subdirectory.
pub(crate) fn submodule_candidates(
    root: &Path,
    file: &str,
    owns_directory: bool,
    name: &str,
    path_attribute: Option<&str>,
) -> Vec<String> {
    let source = Path::new(file);
    let directory = source.parent().unwrap_or_else(|| Path::new(""));
    let candidates = if let Some(value) = path_attribute {
        vec![directory.join(value)]
    } else {
        let module_directory =
            if owns_directory || source.file_name().is_some_and(|n| n == "mod.rs") {
                directory.to_path_buf()
            } else {
                source.with_extension("")
            };
        vec![
            module_directory.join(format!("{name}.rs")),
            module_directory.join(name).join("mod.rs"),
        ]
    };
    candidates
        .iter()
        .map(|candidate| {
            normalize_path(candidate)
                .to_string_lossy()
                .replace('\\', "/")
        })
        .filter(|candidate| root.join(candidate).is_file())
        .collect()
}

fn collect_target_inputs(
    root: &Path,
    source: &Path,
    owns_directory: bool,
    inputs: &mut BTreeSet<String>,
) -> Result<(), String> {
    let relative = relative_input(root, source)?;
    if !inputs.insert(relative.clone()) {
        return Ok(());
    }
    let text = std::fs::read_to_string(source)
        .map_err(|e| format!("scope-gap: Rust input {}: {e}", source.display()))?;
    let directory = source
        .parent()
        .ok_or("scope-gap: Rust source has no directory")?;
    let include = regex::Regex::new(r#"(include|include_str|include_bytes)!\s*\(\s*"([^"]+)""#)
        .expect("input regex");
    for capture in include.captures_iter(&text) {
        let path = normalize_path(&directory.join(&capture[2]));
        if &capture[1] == "include" && path.extension().is_some_and(|e| e == "rs") {
            collect_target_inputs(root, &path, false, inputs)?;
        } else {
            inputs.insert(relative_input(root, &path)?);
        }
    }
    let modules = regex::Regex::new(r#"(?s)(?:#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]\s*)?(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;"#).expect("module regex");
    for capture in modules.captures_iter(&text) {
        let attribute = capture.get(1).map(|path| path.as_str());
        if let Some(value) = attribute {
            // A `path` that leaves the repository must fail closed. The relative candidate
            // path below would silently drop the leading `..`.
            relative_input(root, &directory.join(value))?;
        }
        let child = submodule_candidates(root, &relative, owns_directory, &capture[2], attribute)
            .into_iter()
            .next();
        if let Some(child) = child {
            collect_target_inputs(root, &root.join(child), attribute.is_some(), inputs)?;
        }
    }
    Ok(())
}

pub(crate) fn cargo_impact_graph(
    root: &Path,
    metadata: &serde_json::Value,
) -> Result<CargoImpactGraph, String> {
    let mut graph = CargoImpactGraph::default();
    if let Ok(manifest) = std::fs::read_to_string(root.join("Cargo.toml")) {
        let mut global_section = false;
        for line in manifest.lines().map(str::trim) {
            if line.starts_with('[') {
                global_section = line.starts_with("[profile.")
                    || line.starts_with("[patch.")
                    || line == "[replace]"
                    || line.starts_with("[workspace.lints");
            }
            if global_section && !line.is_empty() && !line.starts_with('#') {
                graph.global_manifest.push_str(line);
                graph.global_manifest.push('\n');
            }
        }
    }
    if let Ok(lock) = std::fs::read_to_string(root.join("Cargo.lock")) {
        let name_pattern =
            regex::Regex::new(r#"(?m)^name\s*=\s*"([^"]+)""#).expect("lock package regex");
        let dependency_pattern = regex::Regex::new(r#"(?m)^\s*"([^" ]+)(?: [^"]*)?",?\s*$"#)
            .expect("lock dependency regex");
        for block in lock.split("[[package]]").skip(1) {
            let name = name_pattern
                .captures(block)
                .ok_or("scope-gap: unsupported Cargo.lock package")?[1]
                .to_owned();
            graph
                .lock_packages
                .entry(name.clone())
                .or_default()
                .insert(block.trim().to_owned());
            if let Some((_, dependencies)) = block.split_once("dependencies = [") {
                let dependencies = dependencies
                    .split(']')
                    .next()
                    .ok_or("scope-gap: unsupported Cargo.lock dependencies")?;
                for capture in dependency_pattern.captures_iter(dependencies) {
                    graph
                        .reverse
                        .entry(capture[1].into())
                        .or_default()
                        .insert(name.clone());
                }
            }
        }
    }
    let packages = metadata["packages"]
        .as_array()
        .ok_or("scope-gap: missing Cargo metadata packages")?;
    let members: BTreeSet<_> = metadata["workspace_members"]
        .as_array()
        .ok_or("scope-gap: missing workspace members")?
        .iter()
        .filter_map(|id| id.as_str())
        .collect();
    let packages: Vec<_> = packages
        .iter()
        .filter(|p| p["id"].as_str().is_some_and(|id| members.contains(id)))
        .collect();
    for package in &packages {
        let name = package["name"]
            .as_str()
            .ok_or("scope-gap: missing package name")?;
        let configuration = serde_json::json!({"dependencies":package["dependencies"],"features":package["features"],"targets":package["targets"],"edition":package["edition"],"version":package["version"],"rust_version":package["rust_version"],"links":package["links"]});
        graph.package_configuration.insert(
            name.into(),
            configuration
                .to_string()
                .replace(&root.to_string_lossy().replace('\\', "/"), "<workspace>")
                .replace(&root.to_string_lossy().replace('\\', "\\\\"), "<workspace>"),
        );
        let manifest = Path::new(
            package["manifest_path"]
                .as_str()
                .ok_or("scope-gap: missing manifest")?,
        );
        let targets = package["targets"]
            .as_array()
            .ok_or("scope-gap: missing package targets")?;
        let mut package_inputs = BTreeSet::from([relative_input(root, manifest)?]);
        graph
            .manifests
            .insert(name.into(), relative_input(root, manifest)?);
        for build in targets.iter().filter(|t| {
            t["kind"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k == "custom-build"))
        }) {
            let source = Path::new(
                build["src_path"]
                    .as_str()
                    .ok_or("scope-gap: missing build source")?,
            );
            collect_target_inputs(root, source, true, &mut package_inputs)?;
        }
        for target in targets {
            let Some(kind) = target["kind"]
                .as_array()
                .and_then(|k| k.first())
                .and_then(|k| k.as_str())
            else {
                return Err("scope-gap: unknown Cargo target kind".into());
            };
            let kind = match kind {
                "lib" | "rlib" | "proc-macro" | "dylib" | "cdylib" | "staticlib" => "lib",
                "bin" | "test" | "example" => kind,
                "custom-build" | "bench" => continue,
                _ => return Err(format!("scope-gap: unknown Cargo target kind {kind}")),
            };
            let target_key = CargoTestTarget {
                package: name.into(),
                kind: kind.into(),
                name: target["name"]
                    .as_str()
                    .ok_or("scope-gap: missing target name")?
                    .into(),
            };
            graph.source_targets.insert(target_key.clone());
            // Cargo reports this kind only for a library target.
            if target["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "proc-macro"))
            {
                graph.proc_macro_targets.insert(target_key.clone());
            }
            if target["test"] != false {
                graph.targets.insert(target_key.clone());
            }
            let mut inputs = package_inputs.clone();
            let target_source = Path::new(
                target["src_path"]
                    .as_str()
                    .ok_or("scope-gap: missing target source")?,
            );
            graph
                .target_roots
                .insert(target_key.clone(), relative_input(root, target_source)?);
            collect_target_inputs(root, target_source, true, &mut inputs)?;
            for input in inputs {
                graph
                    .inputs
                    .entry(input)
                    .or_default()
                    .insert(target_key.clone());
            }
        }
        for dependency in package["dependencies"]
            .as_array()
            .ok_or("scope-gap: missing dependencies")?
        {
            if let Some(dependency_name) = dependency["name"].as_str() {
                graph
                    .reverse
                    .entry(dependency_name.into())
                    .or_default()
                    .insert(name.into());
            }
            if let Some(owner) = packages.iter().find(|p| {
                p["name"] == dependency["name"]
                    && dependency["path"].as_str().is_some_and(|path| {
                        Path::new(path).join("Cargo.toml")
                            == Path::new(p["manifest_path"].as_str().unwrap_or(""))
                    })
            }) {
                graph
                    .reverse
                    .entry(
                        owner["name"]
                            .as_str()
                            .ok_or("scope-gap: missing dependency name")?
                            .into(),
                    )
                    .or_default()
                    .insert(name.into());
            }
        }
    }
    let dynamic_include =
        regex::Regex::new(r#"(?:include|include_str|include_bytes)!\s*\(\s*[^"\s]"#)
            .expect("dynamic include regex");
    for input in graph.inputs.keys().filter(|input| input.ends_with(".rs")) {
        if let Ok(text) = std::fs::read_to_string(root.join(input)) {
            if dynamic_include.is_match(&text) {
                graph.unresolved_inputs.insert(input.clone());
            }
        }
    }
    Ok(graph)
}

pub(crate) fn read_build_script_output(message: &serde_json::Value) -> Result<String, String> {
    let directory = Path::new(
        message["out_dir"]
            .as_str()
            .ok_or("scope-gap: missing build script output directory")?,
    )
    .parent()
    .ok_or("scope-gap: invalid build script output directory")?;
    let output = directory.join("output");
    let stdout = directory.join("run").join("stdout");
    match std::fs::read_to_string(&output) {
        Ok(contents) => Ok(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::read_to_string(&stdout).map_err(|fallback_error| {
                if fallback_error.kind() == std::io::ErrorKind::NotFound {
                    format!(
                        "scope-gap: build-script declarations {} and {}: {fallback_error}",
                        output.display(),
                        stdout.display()
                    )
                } else {
                    format!(
                        "scope-gap: build-script declarations {}: {fallback_error}",
                        stdout.display()
                    )
                }
            })
        }
        Err(error) => Err(format!(
            "scope-gap: build-script declarations {}: {error}",
            output.display()
        )),
    }
}

/// Adds the inputs that a build script declared as inputs of its package targets. The root
/// manifest, the root lock and a directory that holds another workspace package get no owner,
/// because other rules select their tests. A script that declares nothing owns its package
/// directory.
pub(crate) fn add_build_script_inputs(
    graph: &mut CargoImpactGraph,
    root: &Path,
    package: &str,
    directory: &Path,
    output: &str,
) -> Result<(), String> {
    let mut declared = false;
    for line in output.lines() {
        let Some(input) = line
            .strip_prefix("cargo:rerun-if-changed=")
            .or_else(|| line.strip_prefix("cargo::rerun-if-changed="))
        else {
            continue;
        };
        declared = true;
        let path = normalize_path(&directory.join(input));
        if path.components().any(|c| c.as_os_str() == ".git") || !path.starts_with(root) {
            continue;
        }
        let input = relative_input(root, &path)?;
        // An empty input is the repository root, which holds every manifest.
        let prefix = if input.is_empty() {
            String::new()
        } else {
            format!("{input}/")
        };
        let holds_other_package = graph
            .manifests
            .iter()
            .any(|(name, manifest)| name != package && manifest.starts_with(&prefix));
        if input == "Cargo.toml" || input == "Cargo.lock" || holds_other_package {
            continue;
        }
        graph.inputs.entry(input).or_default().extend(
            graph
                .source_targets
                .iter()
                .filter(|target| target.package == package)
                .cloned(),
        );
    }
    if !declared {
        let input = relative_input(root, directory)?;
        graph.inputs.entry(input).or_default().extend(
            graph
                .source_targets
                .iter()
                .filter(|target| target.package == package)
                .cloned(),
        );
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct CargoImpactSelection {
    pub(crate) required: BTreeMap<CargoTestTarget, BTreeSet<String>>,
    pub(crate) documents: Vec<String>,
    pub(crate) issues: Vec<String>,
}

impl CargoImpactSelection {
    pub(crate) fn empty() -> Self {
        CargoImpactSelection {
            required: BTreeMap::new(),
            documents: Vec::new(),
            issues: Vec::new(),
        }
    }
}

/// True for a path that selection treats as documentation: a root-level Markdown file, any file
/// under docs/, or Markdown under .dev/ or .claude/.
pub(crate) fn is_document_path(path: &str) -> bool {
    let markdown = path.ends_with(".md");
    (markdown && !path.contains('/'))
        || path.starts_with("docs/")
        || (markdown && (path.starts_with(".dev/") || path.starts_with(".claude/")))
}

/// The targets that the affected mode selects for `changes`.
pub(crate) fn select_cargo_impact(
    base: &CargoImpactGraph,
    final_graph: &CargoImpactGraph,
    changes: &[String],
) -> CargoImpactSelection {
    select_cargo_impact_reaching(base, final_graph, changes, true)
}

/// The targets of `changes`. With `binary_tests`, which only the affected mode sets, a path that a
/// binary reads also selects every integration test target of that package.
pub(crate) fn select_cargo_impact_reaching(
    base: &CargoImpactGraph,
    final_graph: &CargoImpactGraph,
    changes: &[String],
    binary_tests: bool,
) -> CargoImpactSelection {
    let mut selected = CargoImpactSelection {
        required: BTreeMap::new(),
        documents: Vec::new(),
        issues: Vec::new(),
    };
    for change in changes {
        let mut owners = BTreeSet::new();
        let global = matches!(change.as_str(), "rust-toolchain" | "rust-toolchain.toml")
            || change.starts_with(".cargo/")
            || (change == "Cargo.toml" && base.global_manifest != final_graph.global_manifest);
        for graph in [base, final_graph] {
            let mut direct = BTreeSet::new();
            if global {
                direct.extend(graph.targets.iter().cloned());
            }
            for (input, targets) in &graph.inputs {
                if input == change || change.starts_with(&format!("{input}/")) {
                    direct.extend(targets.iter().cloned());
                }
            }
            owners.extend(direct.iter().cloned());
            // An integration test can start a binary of its package, so a change that a binary
            // reads reaches every integration test target there. Only the final graph is asked,
            // because a test target that the change removed has its own changed path.
            for binary in direct.iter().filter(|t| binary_tests && t.kind == "bin") {
                owners.extend(
                    final_graph
                        .targets
                        .iter()
                        .filter(|t| t.kind == "test" && t.package == binary.package)
                        .cloned(),
                );
            }
            let mut packages: BTreeSet<_> = direct
                .iter()
                .filter(|t| {
                    t.kind == "lib"
                        || graph
                            .targets
                            .iter()
                            .filter(|other| other.package == t.package)
                            .all(|other| direct.contains(other))
                })
                .map(|t| t.package.clone())
                .collect();
            if change == "Cargo.lock" {
                packages.extend(
                    base.lock_packages
                        .keys()
                        .chain(final_graph.lock_packages.keys())
                        .filter(|name| {
                            base.lock_packages.get(*name) != final_graph.lock_packages.get(*name)
                        })
                        .cloned(),
                );
            }
            if change == "Cargo.toml" {
                packages.extend(
                    base.package_configuration
                        .keys()
                        .chain(final_graph.package_configuration.keys())
                        .filter(|name| {
                            base.package_configuration.get(*name)
                                != final_graph.package_configuration.get(*name)
                        })
                        .cloned(),
                );
            }
            loop {
                let old = packages.len();
                for package in packages.clone() {
                    if let Some(consumers) = graph.reverse.get(&package) {
                        packages.extend(consumers.iter().cloned());
                    }
                }
                if packages.len() == old {
                    break;
                }
            }
            owners.extend(
                graph
                    .targets
                    .iter()
                    .filter(|t| packages.contains(&t.package))
                    .cloned(),
            );
        }
        if owners.is_empty() {
            let unresolved: BTreeSet<_> = base
                .unresolved_inputs
                .union(&final_graph.unresolved_inputs)
                .collect();
            if !unresolved.is_empty() {
                selected.issues.push(format!("scope-gap: unmapped changed input {change}; dynamic include declarations require mapping in {}", unresolved.into_iter().cloned().collect::<Vec<_>>().join(", ")));
                continue;
            }
            // A path without a Cargo owner is documentation when it is a root-level
            // Markdown file, any file under docs/, Markdown under .dev/, or Markdown
            // under .claude/.
            if is_document_path(change) {
                selected.documents.push(change.clone());
                continue;
            }
            selected.issues.push(format!("unclassified-path: {change}"));
            continue;
        }
        for owner in owners {
            if final_graph.targets.contains(&owner) {
                selected
                    .required
                    .entry(owner)
                    .or_default()
                    .insert(change.clone());
            } else if final_graph.source_targets.contains(&owner)
                || !final_graph
                    .targets
                    .iter()
                    .any(|t| t.package == owner.package)
            {
                continue;
            } else {
                selected.issues.push(format!(
                    "scope-gap: removed target {}:{} requires replacement coverage",
                    owner.package, owner.name
                ));
            }
        }
    }
    if !changes.is_empty() && selected.required.is_empty() && selected.documents.is_empty() {
        selected
            .issues
            .push("scope-gap: empty required selection after removals".into());
    }
    selected
}

// Only the pipeline_execution_cli integration test, which includes this module by path, calls this.
/// Rejects a declared command whose explicit target misses an affected package target.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn check_declared_targets(
    commands: &[CargoTestCommand],
    selection: &CargoImpactSelection,
) -> Result<(), String> {
    for command in commands {
        for package in &command.packages {
            let required: Vec<_> = selection
                .required
                .keys()
                .filter(|t| &t.package == package)
                .collect();
            if !required.is_empty()
                && !command.all_targets
                && (command.lib || command.bins || !command.targets.is_empty())
                && !required.iter().any(|t| command_selects_target(command, t))
            {
                return Err(format!(
                    "scope-gap: declared wrong target for affected package {package}"
                ));
            }
        }
    }
    Ok(())
}

/// Build options a declared command passes to every unit of its own package, and the
/// package-independent options it passes to other packages.
pub(crate) fn inherited_options(commands: &[CargoTestCommand], package: &str) -> Vec<String> {
    let mut options = Vec::new();
    if let Some(declared) = commands
        .iter()
        .find(|command| command.workspace || command.packages.iter().any(|p| p == package))
        .or_else(|| commands.first())
    {
        let same_scope = declared.workspace || declared.packages.iter().any(|p| p == package);
        let mut args = declared.build_argv.iter().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-p" | "--package" | "--exclude" | "--bin" | "--test" | "--example" | "--bench" => {
                    args.next();
                }
                "--workspace" | "--all" | "--all-targets" | "--lib" | "--bins" | "--tests"
                | "--examples" | "--benches" | "--doc" => {}
                value if value.starts_with("--package=") => {}
                "--features" | "-F" if !same_scope => {
                    args.next();
                }
                "--all-features" | "--no-default-features" if !same_scope => {}
                _ => options.push(arg.clone()),
            }
        }
    }
    options
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnitKind {
    Test,
    Baseline,
    Command,
}

impl UnitKind {
    fn unit_kind_label(self) -> &'static str {
        match self {
            UnitKind::Test => "test",
            UnitKind::Baseline => "baseline",
            UnitKind::Command => "command",
        }
    }
}

/// One selected unit of test work with the reason it was selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectionUnit {
    pub(crate) id: String,
    pub(crate) kind: UnitKind,
    pub(crate) package: Option<String>,
    pub(crate) selector: String,
    pub(crate) filter: Option<String>,
    pub(crate) harness: Vec<String>,
    pub(crate) command: String,
    pub(crate) bound_commit: Option<String>,
    pub(crate) reason: String,
}

impl SelectionUnit {
    pub(crate) fn test(
        package: &str,
        selector: &str,
        filter: Option<&str>,
        harness: &[String],
        options: &[String],
        reason: &str,
    ) -> Self {
        let mut command = format!("cargo test -p {package}");
        for part in std::iter::once(selector).chain(options.iter().map(String::as_str)) {
            if !part.is_empty() {
                command.push(' ');
                command.push_str(part);
            }
        }
        if let Some(filter) = filter {
            command.push(' ');
            command.push_str(filter);
        }
        if !harness.is_empty() {
            command.push_str(" -- ");
            command.push_str(&harness.join(" "));
        }
        SelectionUnit {
            id: String::new(),
            kind: UnitKind::Test,
            package: Some(package.to_owned()),
            selector: selector.to_owned(),
            filter: filter.map(str::to_owned),
            harness: harness.to_vec(),
            command,
            bound_commit: None,
            reason: reason.to_owned(),
        }
    }

    pub(crate) fn exact(&self) -> bool {
        self.harness.iter().any(|arg| arg == "--exact")
    }

    pub(crate) fn ignored(&self) -> bool {
        self.harness.iter().any(|arg| arg == "--ignored")
    }

    pub(crate) fn selection_unit_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "kind": self.kind.unit_kind_label(),
            "package": self.package,
            "selector": self.selector,
            "filter": self.filter,
            "exact": self.exact(),
            "ignored": self.ignored(),
            "harness": self.harness,
            "command": self.command,
            "bound_commit": self.bound_commit,
            "reason": self.reason,
        })
    }

    pub(crate) fn from_json(value: &serde_json::Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        Some(SelectionUnit {
            id: text("id")?,
            kind: match value["kind"].as_str()? {
                "test" => UnitKind::Test,
                "baseline" => UnitKind::Baseline,
                "command" => UnitKind::Command,
                _ => return None,
            },
            package: text("package"),
            selector: text("selector")?,
            filter: text("filter"),
            harness: value["harness"]
                .as_array()?
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?,
            command: text("command")?,
            bound_commit: text("bound_commit"),
            reason: text("reason")?,
        })
    }
}

/// Target selector text for one Cargo test target.
pub(crate) fn target_selector(target: &CargoTestTarget) -> String {
    if target.kind == "lib" {
        "--lib".to_owned()
    } else {
        format!("--{} {}", target.kind, target.name)
    }
}

/// One unit per required target that no declared command without a test filter selects. A unit
/// names its package and target selector, so it never runs a whole crate.
pub(crate) fn target_units(
    selection: &CargoImpactSelection,
    declared: &[CargoTestCommand],
) -> Vec<SelectionUnit> {
    selection
        .required
        .iter()
        .filter(|(target, _)| {
            !declared
                .iter()
                .any(|c| !command_filters_tests(c) && command_selects_target(c, target))
        })
        .map(|(target, changes)| {
            SelectionUnit::test(
                &target.package,
                &target_selector(target),
                None,
                &[],
                &inherited_options(declared, &target.package),
                &format!(
                    "changed input: {}",
                    changes.iter().cloned().collect::<Vec<_>>().join(", ")
                ),
            )
        })
        .collect()
}

/// The doctest and benchmark selectors a declared command names. This engine runs neither.
fn declared_unsupported_selectors(command: &CargoTestCommand) -> Vec<String> {
    command
        .targets
        .iter()
        .filter_map(|(kind, name)| match (kind.as_str(), name.as_str()) {
            ("doc", _) => Some("--doc".to_owned()),
            ("bench", "*") => Some("--benches".to_owned()),
            ("bench", name) => Some(format!("--bench {name}")),
            _ => None,
        })
        .collect()
}

/// The `unsupported-harness: ...` text for a declared command of `role` that names a doctest or
/// benchmark selector.
pub(crate) fn declared_unsupported_issue(command: &CargoTestCommand, role: &str) -> Option<String> {
    let selectors = declared_unsupported_selectors(command);
    (!selectors.is_empty()).then(|| {
        format!(
            "unsupported-harness: declared {role} cargo {} uses {}, which this engine does not run",
            command.argv.join(" "),
            selectors.join(", ")
        )
    })
}

/// True when every target a declared command selects is a doctest or a benchmark.
fn declared_selects_only_unsupported(command: &CargoTestCommand) -> bool {
    let unsupported = declared_unsupported_selectors(command).len();
    unsupported > 0
        && unsupported == command.targets.len()
        && !command.lib
        && !command.bins
        && !command.all_targets
}

/// The reason of a unit that a declared Acceptance command gives.
pub(crate) const DECLARED_ACCEPTANCE_REASON: &str = "declared Acceptance filter";

/// Declared Acceptance commands as units, keeping each filter and harness flag. A command that
/// names a package with no target selector and no filter selects a whole crate, so it yields one
/// scope-gap and no unit. A doctest or benchmark selector yields an unsupported-harness issue and
/// no unit for that part.
pub(crate) fn declared_units(declared: &[CargoTestCommand]) -> (Vec<SelectionUnit>, Vec<String>) {
    let mut units = Vec::new();
    let mut issues = Vec::new();
    for command in declared {
        issues.extend(declared_unsupported_issue(command, "Acceptance"));
        if command.workspace {
            issues.push(format!(
                "scope-gap: workspace Acceptance cargo {} selects whole crates, not run",
                command.argv.join(" ")
            ));
            continue;
        }
        let mut selectors = Vec::new();
        if command.lib {
            selectors.push("--lib".to_owned());
        }
        if command.bins {
            selectors.push("--bins".to_owned());
        }
        for (kind, name) in &command.targets {
            match (kind.as_str(), name.as_str()) {
                ("doc", _) | ("bench", _) => {}
                (kind, "*") => selectors.push(format!("--{kind}s")),
                (kind, name) => selectors.push(format!("--{kind} {name}")),
            }
        }
        if command.all_targets {
            selectors.push("--all-targets".to_owned());
        }
        if declared_selects_only_unsupported(command) {
            continue;
        }
        for package in &command.packages {
            if selectors.is_empty() && command.filter.is_none() {
                issues.push(format!(
                    "scope-gap: whole-crate Acceptance cargo test -p {package} has no target selector and no filter, not run"
                ));
                continue;
            }
            let own = if selectors.is_empty() {
                vec![String::new()]
            } else {
                selectors.clone()
            };
            for selector in &own {
                units.push(SelectionUnit::test(
                    package,
                    selector,
                    command.filter.as_deref(),
                    &command.harness,
                    &inherited_options(std::slice::from_ref(command), package),
                    DECLARED_ACCEPTANCE_REASON,
                ));
            }
        }
    }
    (units, issues)
}

/// Declared Baseline commands as units bound to the Task Base Commit. A command over several
/// packages with no target selector gives one unit per package.
pub(crate) fn baseline_units(
    declared: &[CargoTestCommand],
    base_commit: &str,
) -> Vec<SelectionUnit> {
    declared
        .iter()
        .filter(|command| !declared_selects_only_unsupported(command))
        .flat_map(|command| {
            let no_selector =
                !command.lib && !command.bins && !command.all_targets && command.targets.is_empty();
            let mut seen = HashSet::new();
            let mut packages: Vec<&String> = command
                .packages
                .iter()
                .filter(|package| seen.insert(*package))
                .collect();
            let split = no_selector && packages.len() > 1;
            if !split {
                packages.truncate(1);
            }
            let scopes: Vec<(Option<String>, Vec<String>)> = if split {
                packages
                    .into_iter()
                    .map(|package| (Some(package.clone()), argv_for_package(command, package)))
                    .collect()
            } else {
                vec![(packages.first().map(|p| (*p).clone()), command.argv.clone())]
            };
            scopes.into_iter().map(|(package, argv)| SelectionUnit {
                id: String::new(),
                kind: UnitKind::Baseline,
                package,
                selector: String::new(),
                filter: command.filter.clone(),
                harness: command.harness.clone(),
                command: format!("cargo {}", argv.join(" ")),
                bound_commit: Some(base_commit.to_owned()),
                reason: format!("declared Baseline bound to Task Base Commit {base_commit}"),
            })
        })
        .collect()
}

/// The arguments of `command` with `package` as its only package.
fn argv_for_package(command: &CargoTestCommand, package: &str) -> Vec<String> {
    let mut argv: Vec<String> = vec!["test".into(), "-p".into(), package.to_owned()];
    let mut words = command.argv.iter().skip(1);
    while let Some(word) = words.next() {
        match word.as_str() {
            "-p" | "--package" => {
                words.next();
            }
            value if value.starts_with("--package=") => {}
            // The harness arguments stay as they are.
            "--" => {
                argv.push(word.clone());
                argv.extend(words.by_ref().cloned());
            }
            _ => argv.push(word.clone()),
        }
    }
    argv
}

/// True when a declared command can leave out some cases of a target that it selects.
fn command_filters_tests(command: &CargoTestCommand) -> bool {
    command.filter.is_some()
        || command
            .harness
            .iter()
            .any(|arg| matches!(arg.as_str(), "--skip" | "--ignored" | "--bench"))
}

/// Gives every unit a stable path-safe id, in selection order.
pub(crate) fn number_units(units: &mut [SelectionUnit]) {
    for (index, unit) in units.iter_mut().enumerate() {
        unit.id = format!("unit-{:03}", index + 1);
    }
}

pub(crate) fn command_selects_target(command: &CargoTestCommand, target: &CargoTestTarget) -> bool {
    (command.workspace || command.packages.contains(&target.package))
        && !command.excluded_packages.contains(&target.package)
        && (command.all_targets
            || (command.lib && target.kind == "lib")
            || (command.bins && target.kind == "bin")
            || command
                .targets
                .iter()
                .any(|(kind, name)| kind == &target.kind && (name == "*" || name == &target.name))
            || (!command.lib && !command.bins && command.targets.is_empty()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CargoTestCommand {
    pub(crate) argv: Vec<String>,
    pub(crate) workspace: bool,
    pub(crate) packages: Vec<String>,
    pub(crate) excluded_packages: Vec<String>,
    pub(crate) all_targets: bool,
    pub(crate) lib: bool,
    pub(crate) bins: bool,
    pub(crate) other_targets: bool,
    pub(crate) targets: Vec<(String, String)>,
    pub(crate) filter: Option<String>,
    pub(crate) harness: Vec<String>,
    pub(crate) build_argv: Vec<String>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// Extract one role only. A sibling field always closes the current field.
pub(crate) fn task_commands(block: &str, role: &str) -> Vec<String> {
    let mut selected = false;
    let mut lines = Vec::new();
    for line in block.lines() {
        let line = line.trim();
        let label = line
            .strip_prefix("- **")
            .and_then(|v| v.split_once("**:"))
            .or_else(|| line.strip_prefix("- ").unwrap_or(line).split_once(':'));
        if let Some((name, value)) = label {
            if name
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == ' ' || c == '-')
                && (line.starts_with("- **")
                    || matches!(
                        name,
                        "Baseline"
                            | "Acceptance"
                            | "Files"
                            | "Change"
                            | "Guard"
                            | "Risk"
                            | "Dependencies"
                            | "Depends on"
                            | "Acceptance Contract"
                    ))
            {
                selected = name == role;
                if selected {
                    lines.push(value.trim().to_owned());
                }
                continue;
            }
        }
        if selected {
            lines.push(line.to_owned());
        }
    }
    lines
}

fn parse_command(command: &str) -> Result<Option<CargoTestCommand>, String> {
    let mut words: Vec<&str> = command.split_whitespace().collect();
    if words.first() == Some(&"rtk") {
        words.remove(0);
    }
    if words.first() != Some(&"cargo") || words.get(1) != Some(&"test") {
        return Ok(None);
    }
    let mut parsed = CargoTestCommand {
        argv: words[1..].iter().map(|word| (*word).to_owned()).collect(),
        workspace: false,
        packages: Vec::new(),
        excluded_packages: Vec::new(),
        all_targets: false,
        lib: false,
        bins: false,
        other_targets: false,
        targets: Vec::new(),
        filter: None,
        harness: Vec::new(),
        build_argv: vec!["test".into()],
    };
    let mut doc = false;
    let mut index = 2;
    while index < words.len() {
        let word = words[index];
        if word == "--" {
            index += 1;
            while index < words.len() {
                let arg = words[index];
                match arg {
                    "--exact" | "--ignored" | "--include-ignored" | "--nocapture"
                    | "--show-output" | "--test" | "--bench" | "--test-threads=1" => {
                        parsed.harness.push(arg.into());
                    }
                    "--skip" => {
                        parsed.harness.push(arg.into());
                        index += 1;
                        let value = words
                            .get(index)
                            .filter(|v| !v.starts_with('-'))
                            .ok_or("missing --skip value")?;
                        parsed.harness.push((*value).into());
                    }
                    "--test-threads" => {
                        index += 1;
                        if words.get(index) != Some(&"1") {
                            return Err("internal test parallelism must be one".into());
                        }
                        parsed.harness.push("--test-threads=1".into());
                    }
                    _ => return Err(format!("unsupported libtest argument {arg}")),
                }
                index += 1;
            }
            break;
        }
        let start = index;
        match word {
            "--workspace" | "--all" => {
                if parsed.workspace {
                    return Err("multiple workspace scopes".into());
                }
                parsed.workspace = true;
            }
            "-p" | "--package" | "--bin" | "--test" | "--example" | "--bench" => {
                index += 1;
                let name = words
                    .get(index)
                    .copied()
                    .filter(|name| valid_name(name))
                    .ok_or_else(|| format!("missing or invalid value for {word}"))?;
                if word == "-p" || word == "--package" {
                    parsed.packages.push(name.into());
                } else {
                    parsed
                        .targets
                        .push((word.trim_start_matches('-').into(), name.into()));
                    parsed.other_targets = true;
                }
            }
            value if value.starts_with("--package=") => {
                let name = &value[10..];
                if !valid_name(name) {
                    return Err("invalid package name".into());
                }
                parsed.packages.push(name.into());
            }
            "--all-targets" => parsed.all_targets = true,
            "--lib" => parsed.lib = true,
            "--bins" => parsed.bins = true,
            "--tests" | "--examples" | "--benches" => {
                parsed.other_targets = true;
                let kind = match word {
                    "--tests" => "test",
                    "--examples" => "example",
                    _ => "bench",
                };
                parsed.targets.push((kind.into(), "*".into()));
            }
            "--doc" => {
                doc = true;
                parsed.other_targets = true;
                parsed.targets.push(("doc".into(), "*".into()));
            }
            "--locked"
            | "--offline"
            | "--frozen"
            | "--no-fail-fast"
            | "--release"
            | "--all-features"
            | "--no-default-features" => {}
            "--features" | "-F" | "--target" | "--profile" | "--exclude" => {
                index += 1;
                let value = words
                    .get(index)
                    .filter(|v| {
                        !v.starts_with('-')
                            && v.chars()
                                .all(|c| c.is_ascii_alphanumeric() || "_-,/.".contains(c))
                    })
                    .ok_or_else(|| format!("missing or invalid value for {word}"))?;
                if word == "--exclude" {
                    parsed.excluded_packages.push((**value).to_owned());
                }
                if value.is_empty() {
                    return Err(format!("empty value for {word}"));
                }
            }
            value
                if !value.starts_with('-')
                    && parsed.filter.is_none()
                    && value
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_:.".contains(c)) =>
            {
                parsed.filter = Some(value.into());
                index += 1;
                continue;
            }
            _ => return Err(format!("unsupported argument {word}")),
        }
        parsed
            .build_argv
            .extend(words[start..=index].iter().map(|v| (*v).to_owned()));
        index += 1;
    }
    if parsed.workspace == !parsed.packages.is_empty() {
        return Err("select exactly one workspace or package scope".into());
    }
    if !parsed.workspace && !parsed.excluded_packages.is_empty() {
        return Err("--exclude requires --workspace".into());
    }
    if doc && (parsed.all_targets || parsed.lib || parsed.bins || parsed.targets.len() > 1) {
        return Err("--doc cannot be combined with other target selectors".into());
    }
    if parsed.harness.iter().any(|v| v == "--ignored")
        && parsed.harness.iter().any(|v| v == "--include-ignored")
    {
        return Err("conflicting ignored selection".into());
    }
    Ok(Some(parsed))
}

pub(crate) fn parse_acceptance(lines: &[String]) -> Result<Vec<CargoTestCommand>, String> {
    let mut commands = Vec::new();
    let mut seen = HashSet::new();
    for line in lines {
        let trimmed = line.trim();
        let candidates: Vec<&str> =
            if trimmed.starts_with("cargo test") || trimmed.starts_with("rtk cargo test") {
                vec![trimmed]
            } else {
                let mut spans = Vec::new();
                let mut remaining = line.as_str();
                while let Some((_, after_open)) = remaining.split_once('`') {
                    let Some((span, after_close)) = after_open.split_once('`') else {
                        if after_open.trim_start().starts_with("cargo test")
                            || after_open.trim_start().starts_with("rtk cargo test")
                        {
                            return Err("unterminated Cargo declaration".into());
                        }
                        break;
                    };
                    spans.push(span);
                    remaining = after_close;
                }
                spans
            };
        for candidate in candidates {
            if let Some(command) = parse_command(candidate)? {
                if seen.insert(command.argv.clone()) {
                    commands.push(command);
                }
            }
        }
    }
    Ok(commands)
}

#[cfg(test)]
mod tests {
    use super::parse_acceptance;

    #[test]
    fn path_attribute_leaving_the_repository_fails_closed() {
        // The first case has a file at the place that a dropped `..` would reach.
        for vendor in [true, false] {
            let dir = tempfile::TempDir::new().unwrap();
            let root = dir.path();
            for (path, text) in [
                (
                    "Cargo.toml",
                    "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
                ),
                ("src/lib.rs", "#[path = \"../../vendor/x.rs\"]\nmod x;\n"),
            ] {
                std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
                std::fs::write(root.join(path), text).unwrap();
            }
            if vendor {
                std::fs::create_dir_all(root.join("vendor")).unwrap();
                std::fs::write(root.join("vendor/x.rs"), "").unwrap();
            }
            let path = |relative: &str| root.join(relative).to_string_lossy().into_owned();
            let metadata = serde_json::json!({
                "workspace_members": ["alpha-id"],
                "packages": [{
                    "id": "alpha-id", "name": "alpha", "version": "0.1.0", "edition": "2021",
                    "manifest_path": path("Cargo.toml"), "dependencies": [], "features": {},
                    "targets": [{
                        "kind": ["lib"], "name": "alpha", "src_path": path("src/lib.rs"),
                        "test": true
                    }],
                }],
            });
            let error = super::cargo_impact_graph(root, &metadata).unwrap_err();
            assert!(
                error.starts_with("scope-gap: external input outside repository"),
                "vendor={vendor}: {error}"
            );
        }
    }

    fn build_script_message(directory: &std::path::Path) -> serde_json::Value {
        serde_json::json!({"reason": "build-script-executed", "out_dir": directory.join("out")})
    }

    #[test]
    fn carry_compat_cargo_layout_old_output_is_preserved() {
        let fixture = tempfile::tempdir().unwrap();
        let contents = "cargo:rerun-if-changed=old\r\n";
        std::fs::write(fixture.path().join("output"), contents).unwrap();
        std::fs::create_dir(fixture.path().join("run")).unwrap();
        std::fs::write(fixture.path().join("run/stdout"), "different").unwrap();
        assert_eq!(
            super::read_build_script_output(&build_script_message(fixture.path())).unwrap(),
            contents
        );
    }

    #[test]
    fn carry_compat_cargo_layout_new_stdout_is_read() {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::create_dir(fixture.path().join("run")).unwrap();
        std::fs::write(
            fixture.path().join("run/stdout"),
            "cargo::rerun-if-changed=new\n",
        )
        .unwrap();
        assert_eq!(
            super::read_build_script_output(&build_script_message(fixture.path())).unwrap(),
            "cargo::rerun-if-changed=new\n"
        );
    }

    #[test]
    fn carry_compat_cargo_layout_missing_paths_are_reported() {
        let fixture = tempfile::tempdir().unwrap();
        let error =
            super::read_build_script_output(&build_script_message(fixture.path())).unwrap_err();
        assert!(error.contains(&fixture.path().join("output").display().to_string()));
        assert!(error.contains(
            &fixture
                .path()
                .join("run")
                .join("stdout")
                .display()
                .to_string()
        ));
    }

    #[test]
    fn carry_compat_cargo_layout_output_directory_does_not_fall_back() {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::create_dir(fixture.path().join("output")).unwrap();
        std::fs::create_dir(fixture.path().join("run")).unwrap();
        std::fs::write(fixture.path().join("run/stdout"), "fallback").unwrap();
        let error =
            super::read_build_script_output(&build_script_message(fixture.path())).unwrap_err();
        assert!(error.contains(&fixture.path().join("output").display().to_string()));
        assert!(!error.contains(
            &fixture
                .path()
                .join("run")
                .join("stdout")
                .display()
                .to_string()
        ));
    }

    /// The selection of one changed path that no Cargo target owns.
    fn document_path_impact(path: &str) -> super::CargoImpactSelection {
        let graph = super::CargoImpactGraph::default();
        super::select_cargo_impact(&graph, &graph, &[path.to_owned()])
    }

    #[test]
    fn document_path_claude_markdown_is_documentation() {
        for path in [
            ".claude/skills/demo/SKILL.md",
            ".claude/rules/demo.md",
            ".claude/CLAUDE.md",
        ] {
            assert!(super::is_document_path(path), "{path}");
            let selected = document_path_impact(path);
            assert_eq!(selected.documents, [path]);
            assert!(selected.issues.is_empty(), "{:?}", selected.issues);
        }
    }

    #[test]
    fn document_path_claude_file_other_than_markdown_stays_unclassified() {
        for path in [".claude/settings.json", ".claude/skills/demo/run.sh"] {
            assert!(!super::is_document_path(path), "{path}");
            let selected = document_path_impact(path);
            assert!(selected.documents.is_empty(), "{:?}", selected.documents);
            assert!(
                selected
                    .issues
                    .contains(&format!("unclassified-path: {path}")),
                "{:?}",
                selected.issues
            );
        }
    }

    #[test]
    fn document_path_earlier_classes_are_unchanged() {
        for path in [
            "README.md",
            "AGENTS.md",
            "docs/guide.rst",
            "docs/images/flow.png",
            ".dev/state.md",
            ".dev/plans/demo.md",
        ] {
            assert!(super::is_document_path(path), "{path}");
        }
        for path in [
            "build.sh",
            "notes/guide.md",
            "docs-other/guide.md",
            ".dev/verify/result.json",
            "nested/.claude/guide.md",
            ".claude-other/guide.md",
        ] {
            assert!(!super::is_document_path(path), "{path}");
        }
    }

    #[test]
    fn preserves_order_and_deduplicates_exact_argv() {
        let lines = vec![
            "cargo test -p a --locked".into(),
            "Then `rtk cargo test --workspace` and `cargo test -p a --locked`.".into(),
            "cargo test --locked -p a".into(),
        ];
        let commands = parse_acceptance(&lines).unwrap();
        assert_eq!(
            commands
                .iter()
                .map(|c| c.argv.join(" "))
                .collect::<Vec<_>>(),
            [
                "test -p a --locked",
                "test --workspace",
                "test --locked -p a"
            ]
        );
    }

    #[test]
    fn rejects_entire_invalid_group() {
        let lines = vec!["`cargo test --workspace` and `cargo test -p a --unknown`".into()];
        assert!(parse_acceptance(&lines).is_err());
    }
    #[test]
    fn selected_cases_preserve_targets_features_and_ignored_semantics() {
        let parsed = parse_acceptance(&["cargo test -p demo --bin app --features a,b module::case -- --exact --ignored --skip other --test-threads=1".into()]).unwrap();
        assert_eq!(parsed[0].targets, vec![("bin".into(), "app".into())]);
        assert_eq!(parsed[0].filter.as_deref(), Some("module::case"));
        assert!(parsed[0].harness.contains(&"--ignored".into()));
        assert!(!parsed[0].build_argv.contains(&"module::case".into()));
        assert!(!parsed[0].build_argv.contains(&"--ignored".into()));
        assert!(parsed[0].build_argv.contains(&"a,b".into()));
    }

    #[test]
    fn baseline_and_acceptance_fields_never_share_commands() {
        let block = "- **Acceptance**: `cargo test -p final-pkg --lib new_case`\n- **Baseline**: `cargo test -p base-pkg --lib old_case`\n- **Kept**: `cargo test --workspace`";
        let acceptance = super::task_commands(block, "Acceptance");
        let baseline = super::task_commands(block, "Baseline");
        assert_eq!(
            parse_acceptance(&acceptance).unwrap()[0].packages,
            ["final-pkg"]
        );
        assert_eq!(
            parse_acceptance(&baseline).unwrap()[0].packages,
            ["base-pkg"]
        );
        assert_eq!(parse_acceptance(&acceptance).unwrap().len(), 1);
        assert_eq!(parse_acceptance(&baseline).unwrap().len(), 1);
    }
}
