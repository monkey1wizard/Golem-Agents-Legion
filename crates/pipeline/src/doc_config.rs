//! The documentation policy of a repository: the `documentation` object of the authoritative
//! check block in `.dev/project.md`. It names the paths that count as documentation and the
//! commands that check them.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentationConfig {
    pub paths: Vec<String>,
    pub commands: Vec<Vec<String>>,
}

pub fn portable_command(command: &str) -> Option<Vec<String>> {
    let words: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
    if words.is_empty()
        || words[0].contains('=')
        || matches!(
            words[0].to_ascii_lowercase().as_str(),
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "while"
                | "until"
                | "do"
                | "done"
                | "case"
                | "esac"
                | "in"
                | "function"
                | "select"
                | "return"
                | "exit"
                | "break"
                | "continue"
                | "goto"
                | "call"
                | "rem"
                | "set"
                | "export"
                | "unset"
                | "cd"
                | "pushd"
                | "popd"
                | ":"
                | "."
                | "source"
                | "eval"
                | "exec"
        )
        || !command.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, ' ' | '\t')
                || matches!(ch, '-' | '_' | '.' | '/' | ':' | '=' | ',' | '+')
        })
    {
        return None;
    }
    Some(words)
}

fn valid_path(path: &str) -> bool {
    let bare = path.strip_suffix('/').unwrap_or(path);
    !bare.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains(':')
        && !path
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '*' | '?' | '[' | ']'))
        && bare
            .split('/')
            .all(|part| !part.is_empty() && !part.ends_with(['.', ' ']) && part.trim() == part)
}

pub fn documentation_path_matches(scope: &str, path: &str) -> bool {
    if !valid_path(path) || path.ends_with('/') || !valid_path(scope) || protected_path(path) {
        return false;
    }
    match scope.strip_suffix('/') {
        Some(prefix) => path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/')),
        None => path == scope,
    }
}

fn protected_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    lower.split('/').any(|part| {
        part.starts_with('.')
            || matches!(
                part,
                "crates"
                    | "plugins"
                    | "tools"
                    | "scripts"
                    | "packaging"
                    | "src"
                    | "tests"
                    | "test"
                    | "bin"
                    | "node_modules"
                    | "com.github.copilot"
                    | "commands"
                    | "conventions"
                    | "workflows"
                    | "skills"
                    | "agents"
                    | "rules"
            )
    }) || lower.starts_with("docs/structure/")
        || lower == "docs/glossary.md"
        || matches!(
            file,
            "cargo.toml"
                | "cargo.lock"
                | "package.json"
                | "package-lock.json"
                | "agents.md"
                | "claude.md"
                | "gemini.md"
                | "copilot-instructions.md"
                | "skill.md"
                | "skill.template.md"
                | "config.json"
                | "makefile"
                | "dockerfile"
                | "cmakelists.txt"
                | "requirements.txt"
                | "go.mod"
                | "go.sum"
        )
        || [
            ".rs", ".toml", ".json", ".jsonl", ".ndjson", ".yaml", ".yml", ".js", ".mjs", ".ts",
            ".sh", ".ps1", ".exe", ".py", ".pyi", ".c", ".h", ".cpp", ".hpp", ".cs", ".csproj",
            ".sln", ".java", ".kt", ".go", ".rb", ".php", ".swift", ".dart", ".vue", ".svelte",
            ".jsx", ".tsx", ".cjs", ".mts", ".cts", ".bat", ".cmd", ".psm1", ".psd1", ".ini",
            ".cfg", ".conf", ".lock", ".sql", ".proto", ".wasm", ".dll", ".so",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

pub fn parse_documentation_config(project: &str) -> Option<DocumentationConfig> {
    let after = project.split_once("<!-- gal:authoritative-check -->")?.1;
    let json = after.split_once("```json")?.1.split_once("```")?.0;
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let scope = value.get("documentation")?.as_object()?;
    if scope.len() != 2 {
        return None;
    }
    let paths = scope.get("paths")?.as_array()?;
    let commands = scope.get("command")?.as_array()?;
    if paths.is_empty() || commands.is_empty() {
        return None;
    }
    let paths: Vec<String> = paths
        .iter()
        .map(|value| value.as_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    if paths
        .iter()
        .any(|path| !valid_path(path) || (!path.ends_with('/') && protected_path(path)))
        || paths.iter().collect::<BTreeSet<_>>().len() != paths.len()
    {
        return None;
    }
    let commands: Vec<Vec<String>> = commands
        .iter()
        .map(|value| portable_command(value.as_str()?))
        .collect::<Option<_>>()?;
    if commands.iter().collect::<BTreeSet<_>>().len() != commands.len() {
        return None;
    }
    Some(DocumentationConfig { paths, commands })
}

/// One entry of the `pathChecks` array in the authoritative check block. A changed path that no
/// Cargo target compiles and that is not documentation runs these commands when one of `paths`
/// holds it. An empty `os` list means every platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathCheck {
    pub paths: Vec<String>,
    pub commands: Vec<Vec<String>>,
    pub os: Vec<String>,
}

impl PathCheck {
    /// True when the check runs on the platform named `os`, as `std::env::consts::OS` names it.
    pub fn runs_on(&self, os: &str) -> bool {
        self.os.is_empty() || self.os.iter().any(|listed| listed == os)
    }

    /// True when one of the paths of the check holds `path`. A path with a trailing slash holds
    /// every path under that directory. Any other path holds only itself.
    pub fn covers(&self, path: &str) -> bool {
        self.paths
            .iter()
            .any(|scope| match scope.strip_suffix('/') {
                Some(prefix) => path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/')),
                None => path == scope,
            })
    }
}

/// The `pathChecks` array of the authoritative check block. A block without the key gives an
/// empty list. A malformed entry is an error, because a check that cannot be read must not leave
/// its paths silently unchecked.
pub fn parse_path_checks(project: &str) -> Result<Vec<PathCheck>, String> {
    let Some((_, after)) = project.split_once("<!-- gal:authoritative-check -->") else {
        return Ok(Vec::new());
    };
    let Some(json) = after
        .split_once("```json")
        .and_then(|(_, rest)| rest.split_once("```"))
        .map(|(json, _)| json)
    else {
        return Ok(Vec::new());
    };
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|error| format!("the block is not JSON: {error}"))?;
    let Some(entries) = value.get("pathChecks") else {
        return Ok(Vec::new());
    };
    let entries = entries.as_array().ok_or("pathChecks is not an array")?;
    let strings = |entry: &serde_json::Value, key: &str| -> Result<Vec<String>, String> {
        match entry.get(key) {
            None => Ok(Vec::new()),
            Some(list) => list
                .as_array()
                .ok_or(format!("{key} is not an array"))?
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .ok_or(format!("{key} holds a value that is not a string"))
                })
                .collect(),
        }
    };
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let object = entry
                .as_object()
                .ok_or(format!("pathChecks entry {index} is not an object"))?;
            if let Some(key) = object
                .keys()
                .find(|key| !["paths", "command", "os"].contains(&key.as_str()))
            {
                return Err(format!("pathChecks entry {index} has unknown key {key}"));
            }
            let paths = strings(entry, "paths")?;
            let commands = strings(entry, "command")?;
            let os = strings(entry, "os")?;
            if paths.is_empty() || commands.is_empty() {
                return Err(format!(
                    "pathChecks entry {index} needs non-empty paths and command"
                ));
            }
            if let Some(path) = paths.iter().find(|path| !valid_path(path)) {
                return Err(format!("pathChecks entry {index} has invalid path {path}"));
            }
            if let Some(name) = os
                .iter()
                .find(|name| !["windows", "linux", "macos"].contains(&name.as_str()))
            {
                return Err(format!("pathChecks entry {index} has unknown os {name}"));
            }
            let commands = commands
                .iter()
                .map(|command| {
                    portable_command(command).ok_or(format!(
                        "pathChecks entry {index} has a command that is not portable: {command}"
                    ))
                })
                .collect::<Result<Vec<_>, _>>()?;
            // The regression runner refuses a shell as the program of a unit, so a declaration
            // that names one fails here instead of in the middle of a run.
            if let Some(command) = commands
                .iter()
                .find(|argv| argv.first().is_some_and(|program| shell_program(program)))
            {
                return Err(format!(
                    "pathChecks entry {index} runs a shell, which no test unit may start: {}",
                    command.join(" ")
                ));
            }
            Ok(PathCheck {
                paths,
                commands,
                os,
            })
        })
        .collect()
}

/// True for the programs that the regression runner of `dispatch` refuses as a unit entry point.
fn shell_program(program: &str) -> bool {
    let path = Path::new(program);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        stem.as_str(),
        "cmd" | "powershell" | "pwsh" | "sh" | "bash" | "zsh"
    ) || path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ["cmd", "bat", "ps1"].contains(&ext.to_ascii_lowercase().as_str()))
}

fn git_text(repo_root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(repo_root)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    String::from_utf8(output.stdout).ok()
}

fn resolve_commit(repo: &Path, revision: &str) -> Option<String> {
    if revision.is_empty() || revision.starts_with('-') {
        return None;
    }
    let value = git_text(
        repo,
        &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
    )?;
    let value = value.trim();
    (value.len() == 40 && value.bytes().all(|ch| ch.is_ascii_hexdigit())).then(|| value.to_owned())
}

/// The documentation policy, trusted only when it is identical at the fixed
/// base, at HEAD, and in the worktree. `include_tip` also requires it at the
/// integration branch tip. Finalize passes `false` because that tip may move
/// during the gate. The merge step checks the incoming history instead.
pub fn trusted_documentation_config(
    repo_root: &Path,
    integration_branch: &str,
    include_tip: bool,
) -> Option<DocumentationConfig> {
    let current = std::fs::read_to_string(repo_root.join(".dev/project.md")).ok()?;
    let config = parse_documentation_config(&current)?;
    let head = resolve_commit(repo_root, "HEAD")?;
    let base =
        crate::support::integration_branch::common_base(repo_root, integration_branch, &head)?;
    git_text(repo_root, &["merge-base", "--is-ancestor", &base, "HEAD"])?;
    let tip = if include_tip {
        Some(crate::support::integration_branch::branch_tip(repo_root, integration_branch).ok()?)
    } else {
        None
    };
    for revision in [Some(base.as_str()), Some("HEAD"), tip.as_deref()]
        .into_iter()
        .flatten()
    {
        let project = git_text(repo_root, &["show", &format!("{revision}:.dev/project.md")])?;
        if parse_documentation_config(&project)? != config {
            return None;
        }
    }
    Some(config)
}

/// Locate the authoritative-check command list: the `<!-- gal:authoritative-check -->`
/// marker followed by the next ```json fence. Deterministic structured parse — NOT
/// prose-parse of the Tech-Stack table. Returns `None` when marker/fence/`command`
/// is absent or the fence is not valid JSON.
pub fn locate_authoritative_commands(project_md: &str) -> Option<Vec<String>> {
    let after_marker = project_md.split_once("<!-- gal:authoritative-check -->")?.1;
    let fence_open = after_marker.find("```json")?;
    let after_open = &after_marker[fence_open + "```json".len()..];
    let fence_close = after_open.find("```")?;
    let json = after_open[..fence_close].trim();
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let arr = value.get("command")?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|c| c.as_str().map(str::to_string))
            .collect(),
    )
}

/// The authoritative checks of `project_md` as the one-line command a dispatched
/// reviewer runs once. Several declared commands join with `&&`, so the first failure
/// stops the run. A missing fence, an empty list, or a command that is empty,
/// multi-line, or holds a backtick is an error: a review never starts without a
/// usable command.
pub fn authoritative_review_command(project_md: &str) -> Result<String, String> {
    let commands = locate_authoritative_commands(project_md)
        .ok_or("no <!-- gal:authoritative-check --> json fence in .dev/project.md")?;
    if commands.is_empty() {
        return Err("authoritative-check fence has an empty command array".to_string());
    }
    for command in &commands {
        if command.trim().is_empty() || command.chars().any(char::is_control) {
            return Err("authoritative-check command is empty or spans several lines".to_string());
        }
        if command.contains('`') {
            return Err("authoritative-check command holds a backtick".to_string());
        }
    }
    Ok(commands
        .iter()
        .map(|command| command.trim())
        .collect::<Vec<_>>()
        .join(" && "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_with(json: &str) -> String {
        format!("# Project\n\n<!-- gal:authoritative-check -->\n```json\n{json}\n```\n")
    }

    #[test]
    fn path_checks_parse_paths_commands_and_platforms() {
        let project = project_with(
            r#"{"command":["cargo test"],"pathChecks":[
                {"paths":["tools/writing/"],"command":["node --test tools/writing/tests/a.test.mjs"]},
                {"paths":["packaging/install.ps1"],"command":["node packaging/t.mjs"],"os":["windows"]}
            ]}"#,
        );
        let checks = parse_path_checks(&project).unwrap();
        assert_eq!(checks.len(), 2);
        assert!(checks[0].covers("tools/writing/check.mjs"));
        assert!(!checks[0].covers("tools/writing-other/check.mjs"));
        assert!(checks[0].runs_on("linux") && checks[0].runs_on("windows"));
        assert!(checks[1].covers("packaging/install.ps1"));
        assert!(!checks[1].covers("packaging/install.sh"));
        assert!(checks[1].runs_on("windows") && !checks[1].runs_on("linux"));
        assert_eq!(checks[1].commands, [vec!["node", "packaging/t.mjs"]]);
    }

    #[test]
    fn path_checks_absent_give_an_empty_list() {
        assert!(parse_path_checks("# Project\n").unwrap().is_empty());
        let project = project_with(r#"{"command":["cargo test"]}"#);
        assert!(parse_path_checks(&project).unwrap().is_empty());
    }

    #[test]
    fn path_checks_malformed_are_errors() {
        for entries in [
            r#"{}"#,
            r#"[{"paths":[],"command":["node x"]}]"#,
            r#"[{"paths":["tools/"],"command":[]}]"#,
            r#"[{"paths":["/abs"],"command":["node x"]}]"#,
            r#"[{"paths":["tools/"],"command":["node x | tee y"]}]"#,
            r#"[{"paths":["tools/"],"command":["node x"],"os":["beos"]}]"#,
            r#"[{"paths":["tools/"],"command":["node x"],"when":"always"}]"#,
            r#"[{"paths":["tools/"],"command":["pwsh -File t.ps1"]}]"#,
            r#"[{"paths":["tools/"],"command":["bash -n install.sh"]}]"#,
            r#"[{"paths":["tools/"],"command":["tools/check.ps1"]}]"#,
            r#"[{"paths":["tools/"],"command":["CMD /c check"]}]"#,
        ] {
            let project = project_with(&format!(
                r#"{{"command":["cargo test"],"pathChecks":{entries}}}"#
            ));
            assert!(parse_path_checks(&project).is_err(), "{entries}");
        }
    }

    #[test]
    fn config_requires_nonempty_unique_portable_values() {
        let project =
            |json: &str| format!("<!-- gal:authoritative-check -->\n```json\n{json}\n```");
        assert!(parse_documentation_config(&project(
            r#"{"documentation":{"paths":["docs/"],"command":["node check.mjs --required"]}}"#
        ))
        .is_some());
        for json in [
            r#"{"documentation":{"paths":[],"command":["node check"]}}"#,
            r#"{"documentation":{"paths":["docs/../src"],"command":["node check"]}}"#,
            r#"{"documentation":{"paths":["docs/","docs/"],"command":["node check"]}}"#,
            r#"{"documentation":{"paths":["docs/"],"command":["node check; echo bad"]}}"#,
        ] {
            assert!(parse_documentation_config(&project(json)).is_none());
        }
    }

    #[test]
    fn paths_use_components_and_exclude_contracts() {
        assert!(documentation_path_matches("docs/", "docs/guide.rst"));
        assert!(!documentation_path_matches("docs/", "docs-other/guide.rst"));
        assert!(!documentation_path_matches(
            "docs/",
            "docs/structure/map.ndjson"
        ));
        assert!(!documentation_path_matches(
            "plugins/",
            "plugins/gal-core/commands/x/SKILL.md"
        ));
        assert!(!documentation_path_matches("README.md", "README.md/other"));
        assert!(documentation_path_matches("README.md", "README.md"));
        assert!(!documentation_path_matches(
            "docs/",
            "docs/README.md/../tool.rs"
        ));
        assert!(!documentation_path_matches("docs/", "docs/src/guide.rst"));
    }

    #[test]
    fn invalid_scope_and_command_arrays_cannot_supply_documentation_config() {
        for path in [
            "",
            "/docs/",
            "C:/docs/",
            "../docs/",
            "docs//",
            "docs/./",
            "docs/../",
            "docs\\guide.rst",
            "docs/ guide.rst",
            "docs/*.rst",
        ] {
            let project = format!(
                "<!-- gal:authoritative-check -->\n```json\n{}\n```",
                serde_json::json!({"documentation":{"paths":[path], "command":["check docs"]}})
            );
            assert!(parse_documentation_config(&project).is_none(), "{path}");
        }
        for commands in [
            serde_json::json!([]),
            serde_json::json!([""]),
            serde_json::json!(["check docs", "check\tdocs"]),
            serde_json::json!([7]),
        ] {
            let project = format!(
                "<!-- gal:authoritative-check -->\n```json\n{}\n```",
                serde_json::json!({"documentation":{"paths":["docs/"], "command":commands}})
            );
            assert!(parse_documentation_config(&project).is_none(), "{commands}");
        }
    }
}
