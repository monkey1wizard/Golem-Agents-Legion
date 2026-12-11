use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CargoTestTarget {
    pub package: String,
    pub kind: String,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct CargoImpactGraph {
    pub inputs: BTreeMap<String, BTreeSet<CargoTestTarget>>,
    /// The targets that cargo tests.
    pub targets: BTreeSet<CargoTestTarget>,
    /// Every target with sources, also one that cargo does not test.
    pub source_targets: BTreeSet<CargoTestTarget>,
    pub target_roots: BTreeMap<CargoTestTarget, String>,
    /// The library targets that are procedural macros.
    pub proc_macro_targets: BTreeSet<CargoTestTarget>,
    pub reverse: BTreeMap<String, BTreeSet<String>>,
    lock_packages: BTreeMap<String, BTreeSet<String>>,
    unresolved_inputs: BTreeSet<String>,
    package_configuration: BTreeMap<String, String>,
    global_manifest: String,
    /// Manifest path of each workspace package.
    manifests: BTreeMap<String, String>,
    /// The registry and the module graph of the gal-cli crate in this tree. None when the
    /// workspace has no gal-cli package, and an error when it cannot be read.
    pub cli: Option<Result<crate::cli_reach::CliReach, String>>,
    /// The first segment of every path that each gal-cli integration test target writes.
    cli_target_idents: BTreeMap<String, BTreeSet<String>>,
    /// The workspace crate items that each gal-cli integration test target's source names.
    cli_target_uses: BTreeMap<String, BTreeSet<(String, String)>>,
    /// The registry stamp paths that each gal-cli integration test target's source mentions.
    cli_target_mentions: BTreeMap<String, BTreeSet<String>>,
    /// The (input, target) pairs that only a build script declared.
    build_declared: BTreeSet<(String, CargoTestTarget)>,
    /// The checkout that the graph was read from. A later step reads target sources there.
    root: std::path::PathBuf,
}

/// The package whose integration tests the registry selects.
const CLI_PACKAGE: &str = "gal-cli";

/// The shared base. A change here selects every gal-cli test target and writes the reason. The
/// list is the shared base that the plan names for the first-round selection: the `pipeline::support` and
/// `pipeline::receipt` modules, the `commands/support` and `commands/run_state` modules, and the
/// files that route every subcommand or build the crate (`main.rs`, `commands/mod.rs`, the CLI
/// `Cargo.toml` and `build.rs`, which the module graph reports as unbounded). Add an entry only
/// with the architect's ruling.
const SHARED_BASE_CLI_NODES: [&str; 2] = ["support", "run_state"];
const SHARED_BASE_PIPELINE_MODULES: [&str; 2] = ["support", "receipt"];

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
pub fn submodule_candidates(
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

#[derive(Debug, PartialEq, Eq)]
enum IncludeReference {
    Static { macro_name: String, path: String },
    Dynamic,
}

static INCLUDE_INVOCATION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"\b(include|include_str|include_bytes)\s*!\s*([(\[{])")
        .expect("include invocation regex")
});

fn include_references(source: &str) -> Vec<IncludeReference> {
    let masked = mask_source(source);
    INCLUDE_INVOCATION
        .captures_iter(&masked)
        .map(|capture| {
            let close = match &capture[2] {
                "(" => ')',
                "[" => ']',
                _ => '}',
            };
            let arguments = capture.get(0).map_or(0, |whole| whole.end());
            match static_include_literal(source, &masked, arguments, close) {
                Some(path) => IncludeReference::Static {
                    macro_name: capture[1].to_string(),
                    path,
                },
                None => IncludeReference::Dynamic,
            }
        })
        .collect()
}

fn static_include_literal(
    source: &str,
    masked: &str,
    arguments: usize,
    close: char,
) -> Option<String> {
    let rest = masked[arguments..].trim_start();
    let open = masked.len() - rest.len();
    let body = rest.strip_prefix('"')?;
    let end = open + 1 + body.find('"')?;
    let literal = &source[open + 1..end];
    if literal.contains('\\') {
        return None;
    }
    let tail = masked[end + 1..].trim_start();
    let tail = tail.strip_prefix(',').map_or(tail, str::trim_start);
    tail.starts_with(close).then(|| literal.to_string())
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
    for reference in include_references(&text) {
        let IncludeReference::Static { macro_name, path } = reference else {
            continue;
        };
        let path = normalize_path(&directory.join(path));
        if macro_name == "include" && path.extension().is_some_and(|e| e == "rs") {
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

impl CargoImpactGraph {
    /// Reads the registry, the module graph and the sources of the gal-cli integration tests.
    fn read_cli(&mut self, root: &Path) {
        let Some(manifest) = self.manifests.get(CLI_PACKAGE).cloned() else {
            return;
        };
        let Some(crate_dir) = manifest.strip_suffix("/Cargo.toml").map(str::to_owned) else {
            self.cli = Some(Err("gal-cli sits at the repository root".into()));
            return;
        };
        let engine = self
            .manifests
            .get("gal-engine")
            .and_then(|m| m.strip_suffix("/Cargo.toml"))
            .map(str::to_owned);
        let cli = match crate::cli_reach::CliReach::read(root, &crate_dir, engine.as_deref()) {
            Ok(cli) => cli,
            Err(error) => {
                self.cli = Some(Err(error));
                return;
            }
        };
        let targets: Vec<CargoTestTarget> = self
            .source_targets
            .iter()
            .filter(|t| t.package == CLI_PACKAGE && t.kind == "test")
            .cloned()
            .collect();
        for target in targets {
            let mut idents = BTreeSet::new();
            let mut uses = BTreeSet::new();
            let mut mentions = BTreeSet::new();
            let crate_names: BTreeSet<String> = cli.crate_modules.keys().cloned().collect();
            for (input, owners) in &self.inputs {
                // The build script is an input of every target of its package and names the
                // stamp paths itself, so it says nothing about what a target reads.
                if !input.ends_with(".rs")
                    || input.rsplit('/').next() == Some("build.rs")
                    || !owners.contains(&target)
                {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(root.join(input)) else {
                    self.cli = Some(Err(format!("cannot read {input}")));
                    return;
                };
                let masked = selection_mask(&text, false);
                idents.extend(crate::cli_reach::path_start_idents(&masked));
                uses.extend(crate::cli_reach::crate_uses(&masked, &crate_names));
                for path in &cli.registry.stamp_paths {
                    mentions.extend(path_mentions(&text, path));
                }
            }
            self.cli_target_idents.insert(target.name.clone(), idents);
            self.cli_target_uses.insert(target.name.clone(), uses);
            self.cli_target_mentions.insert(target.name, mentions);
        }
        self.cli = Some(Ok(cli));
    }
}

pub fn cargo_impact_graph(
    root: &Path,
    metadata: &serde_json::Value,
) -> Result<CargoImpactGraph, String> {
    let mut graph = CargoImpactGraph {
        root: root.to_path_buf(),
        ..CargoImpactGraph::default()
    };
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
    graph.read_cli(root);
    for input in graph.inputs.keys().filter(|input| input.ends_with(".rs")) {
        match std::fs::read_to_string(root.join(input)) {
            Ok(text) => {
                if include_references(&text).contains(&IncludeReference::Dynamic) {
                    graph.unresolved_inputs.insert(input.clone());
                }
            }
            Err(_) => {
                graph.unresolved_inputs.insert(input.clone());
            }
        }
    }
    Ok(graph)
}

pub fn read_build_script_output(message: &serde_json::Value) -> Result<String, String> {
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

/// Makes `input` an input of the targets of `package` and remembers the pairs that no source
/// file gave.
fn add_declared_input(graph: &mut CargoImpactGraph, input: &str, package: &str) {
    let targets: Vec<_> = graph
        .source_targets
        .iter()
        .filter(|target| target.package == package)
        .cloned()
        .collect();
    for target in targets {
        if graph
            .inputs
            .entry(input.to_owned())
            .or_default()
            .insert(target.clone())
        {
            graph.build_declared.insert((input.to_owned(), target));
        }
    }
}

/// Adds the inputs that a build script declared as inputs of its package targets. The root
/// manifest, the root lock and a directory that holds another workspace package get no owner,
/// because other rules select their tests. A script that declares nothing owns its package
/// directory.
pub fn add_build_script_inputs(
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
        add_declared_input(graph, &input, package);
    }
    if !declared {
        let input = relative_input(root, directory)?;
        add_declared_input(graph, &input, package);
    }
    Ok(())
}

#[derive(Debug)]
pub struct CargoImpactSelection {
    pub required: BTreeMap<CargoTestTarget, BTreeSet<String>>,
    pub documents: Vec<String>,
    pub issues: Vec<String>,
    /// Each narrowing of the gal-cli test targets, as the changed path and the reason.
    pub narrowed: Vec<(String, String)>,
    /// Each place where the registry rule could not tell and kept a gal-cli test target.
    pub fallbacks: Vec<(String, String)>,
    /// The changed path, the gal-cli test target and the rule that selected it.
    pub kept: Vec<(String, String, String)>,
    /// The libtest filters of the gal bin unit, when every change maps to a module of the crate.
    pub bin_filters: BTreeMap<CargoTestTarget, BTreeSet<String>>,
    /// The gal bin targets whose unit runs without a filter: the changed path and the reason.
    pub bin_whole: BTreeMap<CargoTestTarget, Vec<(String, String)>>,
}

impl CargoImpactSelection {
    pub fn empty() -> Self {
        CargoImpactSelection {
            required: BTreeMap::new(),
            documents: Vec::new(),
            issues: Vec::new(),
            narrowed: Vec::new(),
            fallbacks: Vec::new(),
            kept: Vec::new(),
            bin_filters: BTreeMap::new(),
            bin_whole: BTreeMap::new(),
        }
    }
}

/// True for a path that selection treats as documentation: a root-level Markdown file, any file
/// under docs/, Markdown or HTML under .dev/, or Markdown under .claude/ or .github/.
pub fn is_document_path(path: &str) -> bool {
    let markdown = path.ends_with(".md");
    (markdown && !path.contains('/'))
        || path.starts_with("docs/")
        || ((markdown || path.ends_with(".html")) && path.starts_with(".dev/"))
        || (markdown && (path.starts_with(".claude/") || path.starts_with(".github/")))
}

/// The tested targets of the package whose directory holds `change`, a path that no target
/// compiles, such as a fixture that a test reads at run time. The targets whose sources name the
/// deepest directory above the path, or the path itself, own it. A name counts from the
/// repository root, and also from the package directory from two segments on. When no source
/// names it, or a source cannot be read, every tested target of the package owns it and the flag
/// is set.
fn package_dir_owners(
    graph: &CargoImpactGraph,
    change: &str,
) -> Option<(String, BTreeSet<CargoTestTarget>, bool)> {
    let (package, dir) = graph
        .manifests
        .iter()
        .filter_map(|(name, manifest)| Some((name, manifest.strip_suffix("/Cargo.toml")?)))
        .filter(|(_, dir)| change.starts_with(&format!("{dir}/")))
        .max_by_key(|(_, dir)| dir.len())?;
    let targets: BTreeSet<CargoTestTarget> = graph
        .targets
        .iter()
        .filter(|t| &t.package == package)
        .cloned()
        .collect();
    if targets.is_empty() {
        return None;
    }
    let mut texts = Vec::new();
    for (input, owners) in &graph.inputs {
        let readers: Vec<&CargoTestTarget> =
            owners.iter().filter(|t| targets.contains(*t)).collect();
        if !input.ends_with(".rs") || readers.is_empty() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(graph.root.join(input)) else {
            return Some((package.clone(), targets, true));
        };
        texts.push((text, readers));
    }
    let segments: Vec<&str> = change[dir.len() + 1..].split('/').collect();
    for end in (1..=segments.len()).rev() {
        let relative = segments[..end].join("/");
        let mut names = vec![format!("{dir}/{relative}")];
        if end >= 2 {
            names.push(relative);
        }
        let named: BTreeSet<CargoTestTarget> = texts
            .iter()
            .filter(|(text, _)| {
                names
                    .iter()
                    .any(|name| !path_mentions(text, name).is_empty())
            })
            .flat_map(|(_, readers)| readers.iter().map(|t| (*t).clone()))
            .collect();
        if !named.is_empty() {
            return Some((package.clone(), named, false));
        }
    }
    Some((package.clone(), targets, true))
}

/// Why the gal-cli integration tests that a rule added are kept or left out for one change.
#[derive(Default)]
struct CliOrigin {
    /// A file that the gal-cli binary reads changed, and the binary rule is on.
    binary: bool,
    /// Task mode: a file that the gal-cli binary reads changed, and only the targets of the
    /// handler module itself are wanted.
    task: bool,
    /// A build script of gal-cli declared the changed path as an input.
    build: bool,
    /// The identifiers of the crates that the change reaches, when it reaches gal-cli through a
    /// dependency.
    dependency: Option<BTreeSet<String>>,
}

impl CliOrigin {
    fn any(&self) -> bool {
        self.binary || self.task || self.build || self.dependency.is_some()
    }
}

enum CliVerdict {
    /// Kept by a rule. The text names the rule.
    Keep(String),
    /// Kept because the registry rule cannot tell. The text is the reason.
    Fallback(String),
    /// Left out. The text is the rule that makes the target unaffected.
    Drop(String),
}

/// The paths that `text` names under `root`. A name that stops before a format placeholder
/// is cut back to its last directory. A path that the source writes one segment at a time, each
/// as its own string, names the whole `root`.
fn path_mentions(text: &str, root: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find(root) {
        let start = from + offset;
        let rest = &text[start..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/')))
            .unwrap_or(rest.len());
        let mut token = &rest[..end];
        if rest[end..].starts_with(['{', '%', '$']) {
            token = token.rfind('/').map_or(root, |slash| &token[..slash]);
        }
        let token = token.trim_end_matches('/');
        // A token that ends inside the root, such as a longer directory name, is not a mention.
        if token == root || token.starts_with(&format!("{root}/")) {
            found.insert(token.to_owned());
        }
        from = start + root.len();
    }
    if root.split('/').count() > 1
        && root
            .split('/')
            .all(|segment| text.contains(&format!("\"{segment}\"")))
    {
        found.insert(root.to_owned());
    }
    found
}

/// True when a path that the source names covers `change`, or `change` covers that path.
fn mention_covers(mention: &str, change: &str) -> bool {
    under_path(change, mention) || under_path(mention, change)
}

fn under_path(change: &str, path: &str) -> bool {
    change == path || change.starts_with(&format!("{path}/"))
}

/// The subcommands that a target starts: the registered ones and what their code starts.
fn started_subcommands(
    cli: &crate::cli_reach::CliReach,
    registered: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut all = registered.clone();
    let mut pending: Vec<String> = registered.iter().cloned().collect();
    while let Some(next) = pending.pop() {
        for spawned in cli.registry.spawns.get(&next).into_iter().flatten() {
            if all.insert(spawned.clone()) {
                pending.push(spawned.clone());
            }
        }
    }
    all
}

/// Clause 2: the handler module `module` of a registered subcommand maps the change in `node`.
/// A module under `commands/` maps only through its own subcommands. A node outside `commands/`,
/// such as `gal::<module>`, `init_repo` or another top-level module, handles no subcommand, so the
/// handler modules that name it directly are its only mapping.
fn handler_selects_node(cli: &crate::cli_reach::CliReach, module: &str, node: &str) -> bool {
    module == node || (is_outside_commands(node) && cli.names(module).contains(node))
}

/// True for a node that is not a module under `commands/`.
fn is_outside_commands(node: &str) -> bool {
    node.starts_with("gal::") || node.starts_with("crate::") || node == "init_repo"
}

/// The libtest filter of the gal bin's unit tests that sit under the module of `node`. The
/// trailing `::` keeps `dispatch` from matching `dispatch_script`.
fn module_filter(node: &str) -> String {
    if let Some(module) = node.strip_prefix("crate::") {
        format!("{module}::")
    } else if node.starts_with("gal::") || node == "init_repo" {
        format!("{node}::")
    } else {
        format!("commands::{node}::")
    }
}

/// The filter of the gal bin's unit tests for one change, or the reason the whole unit runs.
fn bin_filter(
    base: &CargoImpactGraph,
    final_graph: &CargoImpactGraph,
    change: &str,
    origin: &CliOrigin,
    whole_package: bool,
) -> Result<Vec<String>, String> {
    if whole_package {
        return Err(
            "the package changed as a whole, through its manifest, lockfile entry or a library"
                .into(),
        );
    }
    if origin.build && origin.binary {
        return Err(format!(
            "{change} is included by the sources of the binary directly or is a build input read next to them"
        ));
    }
    if origin.build && !origin.binary && is_plugin_route(change, origin) {
        return plugin_filters(base, final_graph, change, origin);
    }
    if origin.build {
        return Err(format!("{change} is a build input of the package"));
    }
    if origin.dependency.is_some() {
        return Err(format!(
            "{change} reaches the package through a dependency or a plugin tree"
        ));
    }
    if !(origin.binary || origin.task) {
        return Err(format!("{change} maps to no module of the package"));
    }
    let (Some(Ok(_)), Some(Ok(cli))) = (&base.cli, &final_graph.cli) else {
        return Err("the registry cannot be used".into());
    };
    match cli.locate(change) {
        crate::cli_reach::CliPath::Node(node) => {
            if SHARED_BASE_CLI_NODES.contains(&node.as_str()) {
                Err(format!("{change} is in the shared base module {node}"))
            } else {
                Ok(vec![module_filter(&node)])
            }
        }
        crate::cli_reach::CliPath::Unbounded(reason) => Err(format!("unbounded: {reason}")),
        crate::cli_reach::CliPath::Outside => Err(format!(
            "{change} is read by the binary but is not a module of the crate"
        )),
    }
}

/// The crates through which a plugins file reaches the binary: the embedded core of `gal-engine`
/// and the files that `projection` reads.
const PLUGIN_ROUTES: [&str; 2] = ["gal_engine", "projection"];

/// True when the change is under `plugins/gal-core` and reaches gal-cli through its build script
/// and those crates only. Any other route, and any path in a crate, runs the whole unit.
fn is_plugin_route(change: &str, origin: &CliOrigin) -> bool {
    (change == "plugins/gal-core" || change.starts_with("plugins/gal-core/"))
        && origin.dependency.as_ref().is_some_and(|idents| {
            !idents.is_empty() && idents.iter().all(|i| PLUGIN_ROUTES.contains(&i.as_str()))
        })
}

/// The filters of the modules that call an embedded reader of `gal-engine` directly, and of the
/// modules that name `projection`, for the routes of the change. A module in the shared base, or
/// no module at all, runs the whole unit. A module that reaches `projection` only through an item
/// that `gal-engine` re-exports is not seen.
fn plugin_filters(
    base: &CargoImpactGraph,
    final_graph: &CargoImpactGraph,
    change: &str,
    origin: &CliOrigin,
) -> Result<Vec<String>, String> {
    let (Some(Ok(_)), Some(Ok(cli))) = (&base.cli, &final_graph.cli) else {
        return Err("the registry cannot be used".into());
    };
    let idents = origin.dependency.iter().flatten();
    let mut nodes = BTreeSet::new();
    for ident in idents {
        match ident.as_str() {
            "gal_engine" => {
                let Some(callers) = cli.embedded_callers() else {
                    return Err(format!(
                        "{change} is embedded, and the engine crate was not read"
                    ));
                };
                nodes.extend(callers);
            }
            _ => nodes.extend(cli.crate_users(ident)),
        }
    }
    if nodes.is_empty() {
        return Err(format!(
            "{change} is read through a crate, and no module of the crate calls an embedded reader or names that crate"
        ));
    }
    if let Some(shared) = nodes
        .iter()
        .find(|node| SHARED_BASE_CLI_NODES.contains(&node.as_str()))
    {
        return Err(format!(
            "{change} is read through a crate, and the shared base module {shared} uses it"
        ));
    }
    Ok(nodes.iter().map(|node| module_filter(node)).collect())
}

/// The top-level module of the crate `ident` that `change` sits in. None when the change is not a
/// module file of that crate, or is its `lib.rs`, which counts as the whole crate.
fn dependency_module(change: &str, ident: &str) -> Option<String> {
    let prefix = format!("crates/{}/src/", ident.replace('_', "-"));
    let rest = change.strip_prefix(&prefix)?;
    let first = rest.split('/').next()?.trim_end_matches(".rs");
    (first != "lib").then(|| first.to_owned())
}

/// True when the target's own sources, or the handler module of one of its subcommands, name the
/// part of the crate `ident` that changed. `sub` is the changed top-level module, or None for the
/// whole crate. Only a path written in those sources counts, with no closure over other modules.
fn names_dependency(
    cli: &crate::cli_reach::CliReach,
    graph: &CargoImpactGraph,
    target: &str,
    handlers: &[&str],
    ident: &str,
    sub: Option<&str>,
) -> bool {
    let Some(modules) = cli.crate_modules.get(ident) else {
        // A crate that is not in the workspace: any path that starts at it names it.
        return graph
            .cli_target_idents
            .get(target)
            .is_some_and(|set| set.contains(ident))
            || handlers.iter().any(|module| {
                cli.node_idents
                    .get(*module)
                    .is_some_and(|set| set.contains(ident))
            });
    };
    let hit = |pair: &(String, String)| {
        pair.0 == ident
            && match sub {
                None => true,
                Some(sub) => {
                    pair.1 == sub
                        || pair.1 == "*"
                        || (modules.reexports && !modules.modules.contains(&pair.1))
                }
            }
    };
    graph
        .cli_target_uses
        .get(target)
        .is_some_and(|set| set.iter().any(hit))
        || handlers.iter().any(|module| {
            cli.node_crate_uses
                .get(*module)
                .is_some_and(|set| set.iter().any(hit))
        })
}

/// Decides one gal-cli integration test target for one change, in one tree.
fn cli_verdict(
    graph: &CargoImpactGraph,
    target: &CargoTestTarget,
    change: &str,
    origin: &CliOrigin,
) -> CliVerdict {
    let Some(read) = &graph.cli else {
        return CliVerdict::Keep("no registry".into());
    };
    let cli = match read {
        Ok(cli) => cli,
        Err(error) => {
            return CliVerdict::Fallback(format!("registry: the registry cannot be used: {error}"))
        }
    };
    let Some(entry) = cli.registry.targets.get(&target.name) else {
        return CliVerdict::Fallback(format!(
            "unregistered: {} is not in the registry",
            target.name
        ));
    };
    if entry.unchecked_launch {
        return CliVerdict::Fallback(format!(
            "unchecked: {} starts gal in a way that the wrapper cannot see",
            target.name
        ));
    }
    let started = started_subcommands(cli, &entry.subcommands);
    let mentions = graph.cli_target_mentions.get(&target.name);
    let stamp = cli
        .registry
        .stamp_paths
        .iter()
        .find(|path| under_path(change, path));
    let mut why = Vec::new();
    // The change is under a path that only the version stamp and the embedded gal-core read.
    if let (Some(path), true) = (stamp, origin.build || origin.dependency.is_some()) {
        if started
            .iter()
            .any(|s| cli.is_embedded_direct(s) == Some(true))
        {
            return CliVerdict::Keep("embedded".into());
        }
        if started
            .iter()
            .any(|s| cli.registry.stamp_affects.contains(s))
        {
            return CliVerdict::Keep("stamp".into());
        }
        if mentions.is_some_and(|m| m.iter().any(|mention| mention_covers(mention, change))) {
            return CliVerdict::Keep("source-mention".into());
        }
        why.push(format!(
            "{} registers no subcommand that reads {path} and its source does not name it",
            target.name
        ));
    } else {
        if origin.build {
            return CliVerdict::Fallback(format!("other: {change} is a build input of gal-cli that the registry does not list as stamp-only"));
        }
        if let Some(idents) = &origin.dependency {
            for ident in idents {
                let sub = dependency_module(change, ident);
                if ident == "pipeline"
                    && sub
                        .as_deref()
                        .is_some_and(|s| SHARED_BASE_PIPELINE_MODULES.contains(&s))
                {
                    return CliVerdict::Keep(format!(
                        "shared base: {change} is in pipeline::{}",
                        sub.unwrap_or_default()
                    ));
                }
                let handlers: Vec<&str> = started.iter().filter_map(|s| cli.handler(s)).collect();
                if names_dependency(cli, graph, &target.name, &handlers, ident, sub.as_deref()) {
                    return CliVerdict::Keep(match sub {
                        Some(sub) => format!("direct: names {ident}::{sub}"),
                        None => format!("direct: names {ident}"),
                    });
                }
            }
            why.push(format!(
                "neither {} nor the handler module of one of its subcommands names the part of a crate that {change} changes",
                target.name
            ));
        }
    }
    if origin.binary || origin.task {
        match cli.locate(change) {
            crate::cli_reach::CliPath::Unbounded(reason) => {
                return CliVerdict::Fallback(format!("unbounded: {reason}"))
            }
            crate::cli_reach::CliPath::Outside => {
                return CliVerdict::Fallback(format!(
                    "other: {change} is read by the binary but is not a module of the crate"
                ))
            }
            crate::cli_reach::CliPath::Node(node) => {
                if origin.binary && SHARED_BASE_CLI_NODES.contains(&node.as_str()) {
                    return CliVerdict::Keep(format!("shared base: {change} is in module {node}"));
                }
                let affected = started.iter().filter_map(|s| cli.handler(s)).any(|module| {
                    if origin.binary {
                        handler_selects_node(cli, module, &node)
                    } else {
                        module == node
                    }
                });
                if affected {
                    return CliVerdict::Keep("direct".into());
                }
                why.push(if origin.binary {
                    format!(
                        "no subcommand of {} has module {node} as its handler{}",
                        target.name,
                        if is_outside_commands(&node) {
                            " or has a handler module that names it"
                        } else {
                            ""
                        }
                    )
                } else {
                    format!(
                        "no subcommand of {} has module {node} as its handler",
                        target.name
                    )
                });
            }
        }
    }
    CliVerdict::Drop(why.join("; "))
}

/// The targets that the affected mode selects for `changes`.
pub fn select_cargo_impact(
    base: &CargoImpactGraph,
    final_graph: &CargoImpactGraph,
    changes: &[String],
) -> CargoImpactSelection {
    select_cargo_impact_reaching(base, final_graph, changes, true)
}

/// The targets of `changes`. With `binary_tests`, which only the affected mode sets, a path that a
/// binary reads also selects the integration test targets of that package that it can affect.
/// For package gal-cli the registry decides which: a target is selected only when a fact that the
/// compiler, Cargo or git guarantees says the change can reach it, and every narrowing is written
/// to `narrowed`. Anything the registry cannot answer selects the target and writes `fallbacks`.
pub fn select_cargo_impact_reaching(
    base: &CargoImpactGraph,
    final_graph: &CargoImpactGraph,
    changes: &[String],
    binary_tests: bool,
) -> CargoImpactSelection {
    let mut selected = CargoImpactSelection::empty();
    for change in changes {
        let mut owners = BTreeSet::new();
        let global = matches!(change.as_str(), "rust-toolchain" | "rust-toolchain.toml")
            || change.starts_with(".cargo/")
            || (change == "Cargo.toml" && base.global_manifest != final_graph.global_manifest);
        let mut origin = CliOrigin::default();
        let mut whole_package = false;
        for graph in [base, final_graph] {
            let mut direct = BTreeSet::new();
            let mut build_only = BTreeSet::new();
            if global {
                direct.extend(graph.targets.iter().cloned());
            }
            for (input, targets) in &graph.inputs {
                if input == change || change.starts_with(&format!("{input}/")) {
                    for target in targets {
                        if target.package == CLI_PACKAGE
                            && graph
                                .build_declared
                                .contains(&(input.clone(), target.clone()))
                        {
                            build_only.insert(target.clone());
                        } else {
                            direct.insert(target.clone());
                        }
                    }
                }
            }
            build_only.retain(|target| !direct.contains(target));
            origin.build |= !build_only.is_empty();
            owners.extend(direct.iter().cloned());
            // An integration test can start a binary of its package, so a change that a binary
            // reads reaches the integration test targets there. Only the final graph is asked,
            // because a test target that the change removed has its own changed path. The gal-cli
            // targets are decided by the registry below.
            for binary in direct.iter().filter(|t| t.kind == "bin") {
                if binary.package == CLI_PACKAGE {
                    origin.binary |= binary_tests;
                    origin.task |= !binary_tests;
                } else if binary_tests {
                    owners.extend(
                        final_graph
                            .targets
                            .iter()
                            .filter(|t| t.kind == "test" && t.package == binary.package)
                            .cloned(),
                    );
                }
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
            // The package changed as a whole when its own targets, its lockfile entry or its
            // manifest put it here, and not when only a dependency reaches it below.
            let whole = packages.contains(CLI_PACKAGE);
            whole_package |= whole;
            let changed_packages = packages.clone();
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
            // The integration tests of gal-cli that a dependency reaches are decided below. Its
            // binary stays selected, because its unit tests link every dependency.
            if packages.contains(CLI_PACKAGE) {
                let idents: BTreeSet<String> = changed_packages
                    .iter()
                    .filter(|name| name.as_str() != CLI_PACKAGE)
                    .map(|name| name.replace('-', "_"))
                    .collect();
                if !whole && !idents.is_empty() {
                    origin
                        .dependency
                        .get_or_insert_with(BTreeSet::new)
                        .extend(idents);
                }
            }
            owners.extend(
                graph
                    .targets
                    .iter()
                    .filter(|t| packages.contains(&t.package))
                    .filter(|t| !(t.package == CLI_PACKAGE && t.kind == "test"))
                    .cloned(),
            );
            if whole {
                // The package itself changed as a whole, so each of its targets is an owner.
                owners.extend(
                    graph
                        .targets
                        .iter()
                        .filter(|t| t.package == CLI_PACKAGE)
                        .cloned(),
                );
            }
        }
        // A fixture that a test reads at run time never shows up in dep-info, so without this
        // rule it would be reported as unclassified although its package tests it.
        if owners.is_empty()
            && !global
            && !is_document_path(change)
            && base.unresolved_inputs.is_empty()
            && final_graph.unresolved_inputs.is_empty()
        {
            if let Some((package, found, whole)) = package_dir_owners(final_graph, change) {
                if whole {
                    selected.fallbacks.push((
                        change.clone(),
                        format!(
                            "kept: every test target of package {package} is selected for \
                             {change}: no target compiles it and no source of the package names it"
                        ),
                    ));
                } else {
                    for target in &found {
                        selected.kept.push((
                            change.clone(),
                            target.name.clone(),
                            "its source names the path".into(),
                        ));
                    }
                }
                owners.extend(found);
            }
        }
        if origin.any() {
            let decided: Vec<CargoTestTarget> = final_graph
                .targets
                .iter()
                .filter(|t| t.package == CLI_PACKAGE && t.kind == "test" && !owners.contains(*t))
                .cloned()
                .collect();
            let mut left_out = Vec::new();
            let mut rules = BTreeSet::new();
            let mut fallbacks = BTreeSet::new();
            for target in owners
                .iter()
                .filter(|t| t.package == CLI_PACKAGE && t.kind == "test")
            {
                selected
                    .kept
                    .push((change.clone(), target.name.clone(), "direct owner".into()));
            }
            for target in decided {
                let mut keep = false;
                let mut kept_by = BTreeSet::new();
                let mut drops = Vec::new();
                for graph in [base, final_graph] {
                    match cli_verdict(graph, &target, change, &origin) {
                        CliVerdict::Keep(rule) => {
                            keep = true;
                            kept_by.insert(rule);
                        }
                        CliVerdict::Fallback(reason) => {
                            keep = true;
                            kept_by.insert(reason.split(':').next().unwrap_or("other").to_owned());
                            fallbacks.insert(reason);
                        }
                        CliVerdict::Drop(rule) => drops.push(rule),
                    }
                }
                if keep {
                    selected.kept.push((
                        change.clone(),
                        target.name.clone(),
                        kept_by.into_iter().collect::<Vec<_>>().join("+"),
                    ));
                    owners.insert(target);
                } else {
                    rules.extend(drops);
                    left_out.push(target.name);
                }
            }
            if !left_out.is_empty() {
                selected.narrowed.push((
                    change.clone(),
                    format!(
                        "narrowed: {} gal-cli test targets are not selected for {change}: {}. \
                         Left out: {}",
                        left_out.len(),
                        rules.into_iter().collect::<Vec<_>>().join("; "),
                        left_out.join(", ")
                    ),
                ));
            }
            for reason in fallbacks {
                selected.fallbacks.push((
                    change.clone(),
                    format!("kept: a gal-cli test target stays selected for {change}: {reason}"),
                ));
            }
        }
        // The unit tests of the gal binary are one libtest target. A change that maps to a module of
        // the crate runs the tests under that module. Any other change runs the whole unit.
        for bin in owners
            .iter()
            .filter(|t| t.package == CLI_PACKAGE && t.kind == "bin")
            .cloned()
            .collect::<Vec<_>>()
        {
            match bin_filter(base, final_graph, change, &origin, whole_package) {
                Ok(filters) => {
                    selected.narrowed.push((
                        change.clone(),
                        format!(
                            "narrowed: the unit tests of {} run only the tests under {} for {change}. A test in another module that uses this module is left to the last round",
                            bin.name,
                            filters.join(", ")
                        ),
                    ));
                    selected.bin_filters.entry(bin).or_default().extend(filters);
                }
                Err(reason) => {
                    selected.fallbacks.push((
                        change.clone(),
                        format!(
                            "kept: the unit tests of {} run without a filter for {change}: {reason}",
                            bin.name
                        ),
                    ));
                    selected
                        .bin_whole
                        .entry(bin)
                        .or_default()
                        .push((change.clone(), reason));
                }
            }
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

// Compiled for tests and for the `test-support` feature, because only the pipeline_execution_cli
// integration test of the CLI crate calls this, and that crate enables the feature in its tests.
/// Rejects a declared command whose explicit target misses an affected package target.
#[cfg(any(test, feature = "test-support"))]
#[allow(dead_code)]
pub fn check_declared_targets(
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
pub fn inherited_options(commands: &[CargoTestCommand], package: &str) -> Vec<String> {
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
pub enum UnitKind {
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
pub struct SelectionUnit {
    pub id: String,
    pub kind: UnitKind,
    pub package: Option<String>,
    pub selector: String,
    pub filter: Option<String>,
    pub harness: Vec<String>,
    pub command: String,
    pub bound_commit: Option<String>,
    pub reason: String,
}

impl SelectionUnit {
    pub fn test(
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

    pub fn exact(&self) -> bool {
        self.harness.iter().any(|arg| arg == "--exact")
    }

    pub fn ignored(&self) -> bool {
        self.harness.iter().any(|arg| arg == "--ignored")
    }

    pub fn selection_unit_json(&self) -> serde_json::Value {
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

    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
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
pub fn target_selector(target: &CargoTestTarget) -> String {
    if target.kind == "lib" {
        "--lib".to_owned()
    } else {
        format!("--{} {}", target.kind, target.name)
    }
}

/// One unit per required target that no declared command without a test filter selects. A unit
/// names its package and target selector, so it never runs a whole crate.
pub fn target_units(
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
        .flat_map(|(target, changes)| {
            let changed = changes.iter().cloned().collect::<Vec<_>>().join(", ");
            let options = inherited_options(declared, &target.package);
            let filters: Vec<String> = match (
                selection.bin_whole.contains_key(target),
                selection.bin_filters.get(target),
            ) {
                (false, Some(filters)) => filters.iter().cloned().collect(),
                _ => Vec::new(),
            };
            if filters.is_empty() {
                let why = selection
                    .bin_whole
                    .get(target)
                    .map(|whole| {
                        let reasons: BTreeSet<&str> =
                            whole.iter().map(|(_, r)| r.as_str()).collect();
                        format!(
                            ". No filter: {}",
                            reasons.into_iter().collect::<Vec<_>>().join("; ")
                        )
                    })
                    .unwrap_or_default();
                return vec![SelectionUnit::test(
                    &target.package,
                    &target_selector(target),
                    None,
                    &[],
                    &options,
                    &format!("changed input: {changed}{why}"),
                )];
            }
            filters
                .iter()
                .map(|filter| {
                    SelectionUnit::test(
                        &target.package,
                        &target_selector(target),
                        Some(filter),
                        &[],
                        &options,
                        &format!("changed input: {changed}. Filter: {filter}"),
                    )
                })
                .collect()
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
pub fn declared_unsupported_issue(command: &CargoTestCommand, role: &str) -> Option<String> {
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
pub const DECLARED_ACCEPTANCE_REASON: &str = "declared Acceptance filter";

/// Declared Acceptance commands as units, keeping each filter and harness flag. A command that
/// names a package with no target selector and no filter selects a whole crate, so it yields one
/// scope-gap and no unit. A doctest or benchmark selector yields an unsupported-harness issue and
/// no unit for that part.
pub fn declared_units(declared: &[CargoTestCommand]) -> (Vec<SelectionUnit>, Vec<String>) {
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
pub fn baseline_units(declared: &[CargoTestCommand], base_commit: &str) -> Vec<SelectionUnit> {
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
pub fn number_units(units: &mut [SelectionUnit]) {
    for (index, unit) in units.iter_mut().enumerate() {
        unit.id = format!("unit-{:03}", index + 1);
    }
}

pub fn command_selects_target(command: &CargoTestCommand, target: &CargoTestTarget) -> bool {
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
pub struct CargoTestCommand {
    pub argv: Vec<String>,
    pub workspace: bool,
    pub packages: Vec<String>,
    pub excluded_packages: Vec<String>,
    pub all_targets: bool,
    pub lib: bool,
    pub bins: bool,
    pub other_targets: bool,
    pub targets: Vec<(String, String)>,
    pub filter: Option<String>,
    pub harness: Vec<String>,
    pub build_argv: Vec<String>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// Extract one role only. A sibling field always closes the current field.
pub fn task_commands(block: &str, role: &str) -> Vec<String> {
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

pub fn parse_acceptance(lines: &[String]) -> Result<Vec<CargoTestCommand>, String> {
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

pub fn is_identifier_char(value: char) -> bool {
    value.is_alphanumeric() || value == '_'
}

/// Returns `text` with comment, string and char literal contents replaced by spaces. Line breaks
/// stay and each replaced character gives one space per byte, so line numbers and byte offsets
/// match the original.
pub fn mask_source(text: &str) -> String {
    selection_mask(text, false)
}

/// Blanks comments, and blanks literal contents too unless `keep_literals` is set.
pub fn selection_mask(text: &str, keep_literals: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let blank = |out: &mut String, value: char| match value {
        '\n' | '\r' => out.push(value),
        _ => out.extend(std::iter::repeat_n(' ', value.len_utf8())),
    };
    let mut index = 0;
    while index < chars.len() {
        let current = chars[index];
        let next = chars.get(index + 1).copied();
        let (from, written) = (index, out.len());
        let comment = current == '/' && matches!(next, Some('/' | '*'));
        if current == '/' && next == Some('/') {
            while index < chars.len() && chars[index] != '\n' {
                blank(&mut out, chars[index]);
                index += 1;
            }
        } else if current == '/' && next == Some('*') {
            let mut depth = 0;
            while index < chars.len() {
                if chars[index] == '/' && chars.get(index + 1) == Some(&'*') {
                    depth += 1;
                    out.push_str("  ");
                    index += 2;
                } else if chars[index] == '*' && chars.get(index + 1) == Some(&'/') {
                    depth -= 1;
                    out.push_str("  ");
                    index += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    blank(&mut out, chars[index]);
                    index += 1;
                }
            }
        } else if current == '"' {
            out.push('"');
            index += 1;
            while index < chars.len() {
                if chars[index] == '\\' {
                    out.push(' ');
                    index += 1;
                    if index < chars.len() {
                        blank(&mut out, chars[index]);
                        index += 1;
                    }
                } else if chars[index] == '"' {
                    out.push('"');
                    index += 1;
                    break;
                } else {
                    blank(&mut out, chars[index]);
                    index += 1;
                }
            }
        } else if current == 'r'
            && (index == 0 || !is_identifier_char(chars[index - 1]) || chars[index - 1] == 'b')
            && raw_string_hashes(&chars, index).is_some()
        {
            let hashes = raw_string_hashes(&chars, index).unwrap_or(0);
            let opening = hashes + 2;
            for _ in 0..opening {
                out.push(' ');
            }
            index += opening;
            while index < chars.len() {
                let closes = chars[index] == '"'
                    && (0..hashes).all(|offset| chars.get(index + 1 + offset) == Some(&'#'));
                if closes {
                    for _ in 0..=hashes {
                        out.push(' ');
                    }
                    index += hashes + 1;
                    break;
                }
                blank(&mut out, chars[index]);
                index += 1;
            }
        } else if current == '\'' {
            if next == Some('\\') {
                // The character behind the backslash belongs to the escape, also a quote.
                let end = (index + 3..chars.len().min(index + 14)).find(|&at| chars[at] == '\'');
                match end {
                    Some(end) => {
                        for &value in &chars[index..=end] {
                            blank(&mut out, value);
                        }
                        index = end + 1;
                    }
                    None => {
                        out.push(current);
                        index += 1;
                    }
                }
            } else if chars.get(index + 2) == Some(&'\'') && next != Some('\'') {
                for &value in &chars[index..index + 3] {
                    blank(&mut out, value);
                }
                index += 3;
            } else {
                out.push(current);
                index += 1;
            }
        } else {
            out.push(current);
            index += 1;
        }
        if keep_literals && !comment {
            out.truncate(written);
            out.extend(&chars[from..index]);
        }
    }
    out
}

/// The number of `#` in a raw string opener that starts at `index`, or `None`.
fn raw_string_hashes(chars: &[char], index: usize) -> Option<usize> {
    let hashes = chars[index + 1..]
        .iter()
        .take_while(|value| **value == '#')
        .count();
    (chars.get(index + 1 + hashes) == Some(&'"')).then_some(hashes)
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

    fn include_scan_graph(lib: &str, files: &[(&str, &str)]) -> super::CargoImpactGraph {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(root.join("src/lib.rs"), lib).unwrap();
        for (path, text) in files {
            std::fs::write(root.join(path), text).unwrap();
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
        super::cargo_impact_graph(root, &metadata).unwrap()
    }

    #[test]
    fn include_scan_ignores_macro_text_in_comments_and_strings() {
        let graph = include_scan_graph(
            concat!(
                r#"// include_"#,
                r#"str!("comment.txt")"#,
                "\n",
                r#"/* include"#,
                r#"!("block.rs") */"#,
                "\n",
                r#"const TEXT: &str = "include_"#,
                r#"str!(\"string.txt\")";"#,
                "\n",
            ),
            &[],
        );
        for absent in ["src/comment.txt", "src/block.rs", "src/string.txt"] {
            assert!(!graph.inputs.contains_key(absent), "{absent}");
        }
        assert!(graph.unresolved_inputs.is_empty());
    }

    #[test]
    fn include_scan_static_includes_are_inputs() {
        let graph = include_scan_graph(
            concat!(
                r#"const DATA: &str = include_"#,
                r#"str!("data.txt");"#,
                "\n",
                r#"const BYTES: &[u8] = include_"#,
                r#"bytes!( "bytes.bin" );"#,
                "\n",
            ),
            &[("src/data.txt", ""), ("src/bytes.bin", "")],
        );
        assert!(graph.inputs.contains_key("src/data.txt"));
        assert!(graph.inputs.contains_key("src/bytes.bin"));
        assert!(graph.unresolved_inputs.is_empty());
    }

    #[test]
    fn include_scan_dynamic_and_raw_includes_are_unresolved() {
        for lib in [
            concat!(
                r#"const A: &str = include_"#,
                r#"str!(concat!("a", ".txt"));"#,
                "\n"
            ),
            concat!(r#"const B: &str = include_"#, r#"str!(r"data.txt");"#, "\n"),
            concat!(r#"const C: &str = include_"#, r#"str!("a\"b");"#, "\n"),
        ] {
            let graph = include_scan_graph(lib, &[]);
            assert!(graph.unresolved_inputs.contains("src/lib.rs"), "{lib}");
        }
    }

    #[test]
    fn include_scan_bracket_and_brace_delimiters_are_static_or_dynamic() {
        let graph = include_scan_graph(
            concat!(r#"const A: &str = include_"#, r#"str!["x"];"#, "\n"),
            &[("src/x", "")],
        );
        assert!(graph.inputs.contains_key("src/x"));
        assert!(graph.unresolved_inputs.is_empty());

        for lib in [
            concat!(
                r#"const B: &str = include_"#,
                r#"str!(some_macro!());"#,
                "\n"
            ),
            concat!(
                r#"const C: &str = include_"#,
                r#"str!{ some_macro!() };"#,
                "\n"
            ),
        ] {
            let graph = include_scan_graph(lib, &[]);
            assert!(graph.unresolved_inputs.contains("src/lib.rs"), "{lib}");
        }
    }

    #[test]
    fn include_scan_path_qualified_macro_is_recognized() {
        let graph = include_scan_graph(
            concat!(
                r#"const A: &str = std::include_"#,
                r#"str!("q.txt");"#,
                "\n"
            ),
            &[("src/q.txt", "")],
        );
        assert!(graph.inputs.contains_key("src/q.txt"));
        assert!(graph.unresolved_inputs.is_empty());
    }

    #[test]
    fn include_scan_missing_rs_include_str_target_is_unresolved() {
        let graph = include_scan_graph(
            concat!(r#"const A: &str = include_"#, r#"str!("data.rs");"#, "\n"),
            &[],
        );
        assert!(graph.inputs.contains_key("src/data.rs"));
        assert!(graph.unresolved_inputs.contains("src/data.rs"));
    }

    #[test]
    fn include_scan_suffixed_macro_name_is_not_an_include() {
        let graph = include_scan_graph(
            concat!(r#"const A: &str = my_include_"#, r#"str!("y");"#, "\n"),
            &[],
        );
        assert!(!graph.inputs.contains_key("src/y"));
        assert!(graph.unresolved_inputs.is_empty());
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
    fn document_path_dev_html_and_github_markdown_are_documentation() {
        for path in [
            ".dev/golem-agents-legion-c4-architecture.html",
            ".dev/plans/demo.html",
            ".github/instructions/demo.instructions.md",
            ".github/copilot-instructions.md",
        ] {
            assert!(super::is_document_path(path), "{path}");
            let selected = document_path_impact(path);
            assert_eq!(selected.documents, [path]);
            assert!(selected.issues.is_empty(), "{:?}", selected.issues);
        }
        for path in [
            ".github/workflows/ci.yml",
            "docs-other/page.html",
            "site/index.html",
        ] {
            assert!(!super::is_document_path(path), "{path}");
        }
    }

    /// A workspace with one package `demo` under `crates/demo`, whose test target `reads` names
    /// the fixture directory, and whose test target `other` names nothing. Returns its graph.
    fn package_dir_graph(dir: &std::path::Path, reads: &str) -> super::CargoImpactGraph {
        std::fs::create_dir_all(dir.join("crates/demo/tests")).unwrap();
        std::fs::write(dir.join("crates/demo/tests/reads.rs"), reads).unwrap();
        std::fs::write(dir.join("crates/demo/tests/other.rs"), "fn main() {}").unwrap();
        let target = |name: &str| super::CargoTestTarget {
            package: "demo".into(),
            kind: "test".into(),
            name: name.into(),
        };
        let mut graph = super::CargoImpactGraph {
            root: dir.to_path_buf(),
            ..super::CargoImpactGraph::default()
        };
        graph
            .manifests
            .insert("demo".into(), "crates/demo/Cargo.toml".into());
        for name in ["reads", "other"] {
            graph.targets.insert(target(name));
            graph.inputs.insert(
                format!("crates/demo/tests/{name}.rs"),
                [target(name)].into(),
            );
        }
        graph
    }

    #[test]
    fn package_dir_path_selects_the_target_whose_source_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let graph = package_dir_graph(
            dir.path(),
            r#"const DIR: &str = "tests/fixtures/gate"; fn main() {}"#,
        );
        let path = "crates/demo/tests/fixtures/gate/bad/one.rs".to_owned();
        let selected = super::select_cargo_impact(&graph, &graph, std::slice::from_ref(&path));
        assert!(selected.issues.is_empty(), "{:?}", selected.issues);
        let names: Vec<&str> = selected.required.keys().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["reads"]);
        assert!(selected.fallbacks.is_empty(), "{:?}", selected.fallbacks);
    }

    #[test]
    fn package_dir_path_that_no_source_names_selects_the_whole_package() {
        let dir = tempfile::tempdir().unwrap();
        let graph = package_dir_graph(dir.path(), "fn main() {}");
        let path = "crates/demo/tests/fixtures/gate/bad/one.rs".to_owned();
        let selected = super::select_cargo_impact(&graph, &graph, std::slice::from_ref(&path));
        assert!(selected.issues.is_empty(), "{:?}", selected.issues);
        let names: Vec<&str> = selected.required.keys().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["other", "reads"]);
        assert!(
            selected
                .fallbacks
                .iter()
                .any(|(change, reason)| change == &path
                    && reason.contains("every test target of package demo")),
            "{:?}",
            selected.fallbacks
        );
    }

    #[test]
    fn path_outside_every_package_dir_stays_unclassified() {
        let dir = tempfile::tempdir().unwrap();
        let graph = package_dir_graph(dir.path(), "fn main() {}");
        for path in ["tools/demo/run.mjs", "crates/demo-other/data.txt"] {
            let selected = super::select_cargo_impact(&graph, &graph, &[path.to_owned()]);
            assert!(
                selected
                    .issues
                    .contains(&format!("unclassified-path: {path}")),
                "{path}: {:?}",
                selected.issues
            );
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

#[cfg(test)]
mod cli_tests;
