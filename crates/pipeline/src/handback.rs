//! The pure parts of the pipeline handback check: the decision tuple, the goal record parse, the
//! human handback blocks, the stop and continue action rules, and the receipt text.

use crate::receipt::checked_task_ids;
use crate::stop_reason::{HUMAN_REASONS, PROMPT_SIZE_REASON};
use std::collections::BTreeMap;
use std::path::Path;

pub const DECISIONS: [&str; 8] = [
    "continue",
    "goal-verified",
    "design-defect",
    "format-repair",
    "gal-defect",
    "human-required",
    "retry-ceiling",
    "stop-at",
];

pub const RUN_GOAL_BACKWARD_VERIFICATION: &str = "run-goal-backward-verification";

pub const NO_CONTINUE_ACTION: &str = "none";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandbackTuple {
    pub decision: String,
    pub reason: String,
    pub voluntary_response_authorized: bool,
    pub continue_action: String,
}

#[derive(Debug, Clone, Default)]
pub struct GoalRecord {
    pub values: BTreeMap<String, String>,
    pub generic_evidence: Vec<String>,
    pub must_haves: BTreeMap<usize, String>,
    pub commands: Vec<String>,
    pub schema_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalBindingResult {
    pub prompt_path: bool,
    pub prompt_hash: bool,
    pub head: bool,
    pub checked_task_projection: bool,
    pub cursor: bool,
    pub must_haves: bool,
    pub commands: bool,
    pub verdict: bool,
}

impl GoalBindingResult {
    pub fn predicate_states(&self) -> impl Iterator<Item = (&'static str, Option<bool>)> + '_ {
        [
            ("prompt-path", Some(self.prompt_path)),
            ("prompt-hash", Some(self.prompt_hash)),
            ("head", Some(self.head)),
            (
                "checked-task-projection",
                Some(self.checked_task_projection),
            ),
            ("cursor", Some(self.cursor)),
            ("must-haves", Some(self.must_haves)),
            ("commands", Some(self.commands)),
            ("verdict", Some(self.verdict)),
        ]
        .into_iter()
    }

    pub fn passed(&self) -> bool {
        self.predicate_states()
            .all(|(_, state)| state.unwrap_or(true))
    }

    pub fn failed_predicates(&self) -> Vec<&'static str> {
        self.predicate_states()
            .filter_map(|(name, state)| (state == Some(false)).then_some(name))
            .collect()
    }
}

pub trait GoalBindingEvaluation: Sized {
    fn from_goal_binding(result: GoalBindingResult) -> Self;
    fn from_goal_binding_failure() -> Self;
}

impl GoalBindingEvaluation for GoalBindingResult {
    fn from_goal_binding(result: GoalBindingResult) -> Self {
        result
    }

    fn from_goal_binding_failure() -> Self {
        Self {
            prompt_path: false,
            prompt_hash: false,
            head: false,
            checked_task_projection: false,
            cursor: false,
            must_haves: false,
            commands: false,
            verdict: false,
        }
    }
}

impl GoalBindingEvaluation for bool {
    fn from_goal_binding(result: GoalBindingResult) -> Self {
        result.passed()
    }

    fn from_goal_binding_failure() -> Self {
        false
    }
}

#[derive(Debug, Clone, Default)]
pub struct HumanHandback {
    reason: String,
    status: String,
    task: String,
    phase: String,
    producer: String,
    producer_state: String,
    next_human_step: String,
    what_to_check: String,
    expected_result: String,
    pass_fail_rule: String,
    head: String,
    baseline_head: Option<String>,
    observed_head: Option<String>,
}

/// A recorded digest must be 64 hex characters before it is compared. Without
/// this an empty recorded value matched an empty computed value, mirroring the
/// `valid_head` guard the sibling predicate already had.
pub fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn parse_key_values(text: &str) -> GoalRecord {
    let mut record = GoalRecord::default();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((key, value)) = trimmed.split_once(':') {
            let exact_key = key.trim();
            let key = exact_key.to_ascii_lowercase().replace([' ', '-'], "_");
            let value = value.trim().trim_matches('`').to_string();
            if key == "command" || key == "commands" {
                if !value.is_empty() {
                    record.commands.push(value);
                }
            } else if key == "evidence" {
                if !value.is_empty() {
                    record.generic_evidence.push(value);
                }
            } else if exact_key.starts_with("must_have") {
                match must_have_index(exact_key) {
                    Some(index) if !value.is_empty() => {
                        if record.must_haves.insert(index, value).is_some() {
                            record.schema_error = true;
                        }
                    }
                    _ => record.schema_error = true,
                }
            } else if key.starts_with("must_have") {
                record.schema_error = true;
            } else {
                record.values.insert(key, value);
            }
        }
    }
    record
}

pub fn must_have_index(key: &str) -> Option<usize> {
    let suffix = key.strip_prefix("must_have_")?;
    let index = suffix.parse::<usize>().ok()?;
    (index > 0 && suffix == index.to_string()).then_some(index)
}

pub fn complete_must_haves(record: &GoalRecord) -> bool {
    !record.schema_error
        && !record.must_haves.is_empty()
        && record
            .must_haves
            .keys()
            .copied()
            .eq(1..=record.must_haves.len())
}

pub fn value<'a>(record: &'a GoalRecord, names: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .find_map(|name| record.values.get(*name).map(String::as_str))
}

pub fn valid_head(value: &str) -> bool {
    (7..=40).contains(&value.len()) && value.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn task_id(value: &str) -> bool {
    value.len() > 2 && value.starts_with("T-") && value[2..].chars().all(|c| c.is_ascii_digit())
}

pub fn checked_projection(text: &str) -> String {
    let checked = checked_task_ids(text).into_iter().collect::<Vec<_>>();
    checked.join(",")
}

pub fn normalize_path_str(s: &str) -> String {
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    s.replace('\\', "/")
}

pub fn normalize_path(p: &Path) -> String {
    normalize_path_str(&p.to_string_lossy())
}

pub fn path_matches(recorded: &str, expected_path: &Path, repo: &Path) -> bool {
    let norm_expected = normalize_path(expected_path);
    let norm_recorded = normalize_path_str(recorded);
    if norm_recorded == norm_expected {
        return true;
    }
    let norm_abs_recorded = normalize_path(&repo.join(recorded));
    norm_abs_recorded == norm_expected
}

pub fn parse_human_blocks(prompt: &str) -> Vec<HumanHandback> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = prompt.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let Some(reason) = line.trim().strip_prefix("#### Human Handback — ") else {
            continue;
        };
        let mut block = HumanHandback {
            reason: reason.trim().to_string(),
            ..Default::default()
        };
        for row in lines
            .iter()
            .skip(index + 1)
            .take_while(|row| !row.trim().starts_with("#### "))
            .take(16)
        {
            let row = row.trim();
            let row = row.strip_prefix("- ").unwrap_or(row);
            let Some((key, value)) = row.split_once(':') else {
                continue;
            };
            let value = value.trim().to_string();
            match key.trim() {
                "Status" => block.status = value,
                "Reason" => block.reason = value,
                "Task" => block.task = value,
                "Phase" => block.phase = value,
                "Producer" => block.producer = value,
                "Producer state" => block.producer_state = value,
                "Next human step" => block.next_human_step = value,
                "What to check" => block.what_to_check = value,
                "Expected result" => block.expected_result = value,
                "Pass/fail rule" => block.pass_fail_rule = value,
                "Git HEAD" => block.head = value,
                "Baseline HEAD" => block.baseline_head = Some(value),
                "Observed HEAD" => block.observed_head = Some(value),
                _ => {}
            }
        }
        blocks.push(block);
    }
    blocks
}

pub fn expected_producer(reason: &str) -> &'static str {
    match reason {
        "security-protected-path" => "AUDITOR",
        "goal-gaps-blocked" => "VERIFY",
        "head-drift" => "PIPELINE",
        "boundary-scope-decision" => "BOUNDARY",
        "convergence-human-repair" => "CONVERGE",
        PROMPT_SIZE_REASON => "PIPELINE",
        _ => "",
    }
}

pub fn valid_human(prompt: &str, reason: &str, task: &str, phase: &str, head: &str) -> bool {
    if !HUMAN_REASONS.contains(&reason) {
        return false;
    }
    let open_blocks = parse_human_blocks(prompt)
        .into_iter()
        .filter(|block| block.status == "OPEN")
        .collect::<Vec<_>>();
    if open_blocks.len() != 1 {
        return false;
    }
    let block = &open_blocks[0];
    if block.status != "OPEN"
        || block.reason != reason
        || block.task != task
        || block.phase != phase
        || block.producer != expected_producer(reason)
        || block.producer_state.is_empty()
        || block.next_human_step.is_empty()
        || block.what_to_check.is_empty()
        || block.expected_result.is_empty()
        || block.pass_fail_rule.is_empty()
        || block.head != head
    {
        return false;
    }
    if !valid_head(&block.head) {
        return false;
    }
    if reason == "head-drift" {
        match (&block.baseline_head, &block.observed_head) {
            (Some(base), Some(observed)) => {
                valid_head(base) && valid_head(observed) && base != observed && observed == head
            }
            _ => false,
        }
    } else {
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopAtState {
    Invalid,
    Pending,
    Stale,
    Reached,
}

/// How a produced handback decision ends the pipeline operation. `None` keeps it open.
/// `Some(None)` records completion, and `Some(Some(reason))` records a stop.
pub fn handback_termination(tuple: &HandbackTuple) -> Option<Option<&str>> {
    match tuple.decision.as_str() {
        "goal-verified" => Some(None),
        "human-required" => HUMAN_REASONS
            .contains(&tuple.reason.as_str())
            .then_some(Some(tuple.reason.as_str())),
        "retry-ceiling" | "stop-at" | "design-defect" | "gal-defect" => {
            Some(Some(tuple.decision.as_str()))
        }
        _ => None,
    }
}

pub fn valid_continue_action(decision: &str, action: &str) -> bool {
    if decision != "continue" {
        return action == NO_CONTINUE_ACTION;
    }
    if action == RUN_GOAL_BACKWARD_VERIFICATION {
        return true;
    }
    for prefix in ["repair-stop-at-target ", "repair-stop-at-convergence "] {
        if let Some(target) = action.strip_prefix(prefix) {
            return task_id(target);
        }
    }
    let Some(rest) = action.strip_prefix("/gal pipeline <prompt> from ") else {
        return false;
    };
    let parts = rest.split_whitespace().collect::<Vec<_>>();
    match parts.as_slice() {
        [task] => task_id(task),
        [task, "stop-at", target] => task_id(task) && task_id(target),
        _ => false,
    }
}

/// A coordinator stop (design-defect, format-repair or gal-defect) overrides
/// only an unauthorized `continue`.
pub fn design_stop_can_override(tuple: &HandbackTuple) -> bool {
    tuple.decision == "continue" && !tuple.voluntary_response_authorized
}

/// Closed reasons of the `gal-defect` decision.
pub const GAL_DEFECT_REASONS: [&str; 2] = ["format-repair-exhausted", "executor-failure"];

/// Map the prefix of a coordinator `Blocked` reason to its stop token. Both the
/// handback read and the usage stop reason mapping use this one table.
pub fn blocked_reason_stop_token(reason: &str) -> Option<&'static str> {
    if reason.starts_with("design-defect:") {
        Some("design-defect")
    } else if reason.starts_with("format-repair:") {
        Some("format-repair")
    } else if reason.starts_with("format-repair-exhausted:")
        || reason.starts_with("executor-failure:")
    {
        Some("gal-defect")
    } else {
        None
    }
}

/// The `gal-defect` reason of a coordinator `Blocked` reason, from the closed set.
pub fn gal_defect_reason(reason: &str) -> Option<&'static str> {
    let prefix = reason.split_once(':')?.0;
    GAL_DEFECT_REASONS
        .into_iter()
        .find(|known| *known == prefix)
}

/// The archive directory kind and phase that a coordinator stop points at.
pub fn stop_archive_kind(reason: &str) -> Option<(&'static str, &str)> {
    let (prefix, phase) = reason.split_once(':')?;
    let kind = match prefix {
        "format-repair" | "format-repair-exhausted" => "format-resend",
        "executor-failure" => "executor-redispatch",
        _ => return None,
    };
    Some((kind, phase))
}

/// Repo-relative archive directory of a coordinator stop:
/// `.dev/pipeline/<scope>/<task>/<kind>/<phase>/attempt-<n>`.
pub fn stop_archive_dir(
    scope: &str,
    task: &str,
    reason: &str,
    retry_attempt: u32,
) -> Option<String> {
    let (kind, phase) = stop_archive_kind(reason)?;
    Some(format!(
        ".dev/pipeline/{scope}/{task}/{kind}/{phase}/attempt-{}",
        retry_attempt.saturating_add(1)
    ))
}

/// The handback tuple of a coordinator stop.
pub fn coordinator_stop_tuple(reason: &str) -> Option<HandbackTuple> {
    match blocked_reason_stop_token(reason)? {
        "design-defect" => Some(
            (
                "design-defect",
                "same-premise-gate-repair",
                true,
                NO_CONTINUE_ACTION,
            )
                .into(),
        ),
        "format-repair" => Some(("format-repair", "none", false, NO_CONTINUE_ACTION).into()),
        "gal-defect" => Some(
            (
                "gal-defect",
                gal_defect_reason(reason)?,
                true,
                NO_CONTINUE_ACTION,
            )
                .into(),
        ),
        _ => None,
    }
}

impl From<(&str, &str, bool, &str)> for HandbackTuple {
    fn from(value: (&str, &str, bool, &str)) -> Self {
        Self {
            decision: value.0.to_string(),
            reason: value.1.to_string(),
            voluntary_response_authorized: value.2,
            continue_action: value.3.to_string(),
        }
    }
}

impl From<(&str, &str, bool, String)> for HandbackTuple {
    fn from(value: (&str, &str, bool, String)) -> Self {
        Self {
            decision: value.0.to_string(),
            reason: value.1.to_string(),
            voluntary_response_authorized: value.2,
            continue_action: value.3,
        }
    }
}

pub fn render(
    tuple: &HandbackTuple,
    bindings: &str,
    action: Option<&str>,
    revision: Option<u64>,
    commit: Option<&str>,
) -> String {
    let fields = match revision {
        Some(revision) => format!(
            "coordinator_revision: {revision}\ncoordinator_commit: {}\ntyped_action: {}\n",
            commit.unwrap_or("none"),
            action.unwrap_or("none")
        ),
        None => String::new(),
    };
    format!(
        "# pipeline-handback-check receipt\n\ndecision: {}\nreason: {}\nvoluntary_response_authorized: {}\ncontinue_action: {}\nrepair_disposition: owner\nrepair_context: unavailable\nrepair_context_authority: none\n{}\n{}\n",
        tuple.decision,
        tuple.reason,
        tuple.voluntary_response_authorized,
        tuple.continue_action,
        fields,
        bindings
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tid(number: u32) -> String {
        format!("T-{number:02}")
    }

    fn tuple(decision: &str, reason: &str, authorized: bool, action: &str) -> HandbackTuple {
        (decision, reason, authorized, action).into()
    }

    #[test]
    fn a_continue_action_is_valid_only_for_a_continue_decision() {
        assert!(valid_continue_action(
            "continue",
            RUN_GOAL_BACKWARD_VERIFICATION
        ));
        assert!(valid_continue_action(
            "continue",
            &format!("/gal pipeline <prompt> from {} stop-at {}", tid(2), tid(4))
        ));
        assert!(!valid_continue_action(
            "continue",
            "/gal pipeline <prompt> from next"
        ));
        assert!(valid_continue_action("goal-verified", NO_CONTINUE_ACTION));
        assert!(!valid_continue_action(
            "goal-verified",
            RUN_GOAL_BACKWARD_VERIFICATION
        ));
    }

    #[test]
    fn a_coordinator_stop_maps_to_its_decision_and_archive_directory() {
        let stop = coordinator_stop_tuple("executor-failure:implement").expect("gal-defect");
        assert_eq!(stop.decision, "gal-defect");
        assert_eq!(stop.reason, "executor-failure");
        assert_eq!(
            stop_archive_dir("scope", &tid(1), "executor-failure:implement", 0).as_deref(),
            Some(
                format!(
                    ".dev/pipeline/scope/{}/executor-redispatch/implement/attempt-1",
                    tid(1)
                )
                .as_str()
            )
        );
        assert!(coordinator_stop_tuple("unknown:x").is_none());
    }

    #[test]
    fn a_termination_follows_the_decision_and_only_a_continue_can_be_overridden() {
        assert_eq!(
            handback_termination(&tuple(
                "human-required",
                "head-drift",
                true,
                NO_CONTINUE_ACTION
            )),
            Some(Some("head-drift"))
        );
        assert_eq!(
            handback_termination(&tuple(
                "continue",
                "none",
                false,
                RUN_GOAL_BACKWARD_VERIFICATION
            )),
            None
        );
        assert!(design_stop_can_override(&tuple(
            "continue",
            "none",
            false,
            RUN_GOAL_BACKWARD_VERIFICATION
        )));
    }

    #[test]
    fn a_goal_record_parse_reports_a_gap_in_the_must_have_numbers() {
        let record = parse_key_values("Must have 1: a\nmust_have_1: a\nmust_have_3: c\n");
        assert!(!complete_must_haves(&record));
        assert!(complete_must_haves(&parse_key_values(
            "must_have_1: a\nmust_have_2: b\n"
        )));
    }

    #[test]
    fn design_stop_preserves_safety_and_completion_decisions() {
        for decision in [
            "human-required",
            "retry-ceiling",
            "stop-at",
            "goal-verified",
        ] {
            assert!(
                !design_stop_can_override(&tuple(decision, "existing", true, NO_CONTINUE_ACTION)),
                "design stop must preserve {decision}"
            );
        }
        assert!(design_stop_can_override(&tuple(
            "continue",
            "none",
            false,
            RUN_GOAL_BACKWARD_VERIFICATION
        )));
    }

    #[test]
    fn terminal_decisions_reject_executable_continue_actions() {
        let t1 = tid(1);
        for decision in [
            "goal-verified",
            "human-required",
            "retry-ceiling",
            "stop-at",
        ] {
            assert!(!valid_continue_action(
                decision,
                RUN_GOAL_BACKWARD_VERIFICATION
            ));
            assert!(!valid_continue_action(
                decision,
                &format!("/gal pipeline <prompt> from {t1}")
            ));
            assert!(valid_continue_action(decision, NO_CONTINUE_ACTION));
        }
    }

    #[test]
    fn decisions_are_ordered() {
        assert_eq!(
            DECISIONS,
            [
                "continue",
                "goal-verified",
                "design-defect",
                "format-repair",
                "gal-defect",
                "human-required",
                "retry-ceiling",
                "stop-at",
            ]
        );
    }

    #[test]
    fn compatibility_pipeline_contract_generated_action_grammar_and_stop_at() {
        let task = tid(7);
        let generated = format!("/gal pipeline <prompt> from {task} stop-at {task}");
        assert!(valid_continue_action("continue", &generated));
        assert!(valid_continue_action(
            "continue",
            &format!("/gal pipeline <prompt> from {task}")
        ));
        assert!(!valid_continue_action(
            "continue",
            &format!("/gal pipeline <prompt> from {task} stop-at T-x")
        ));
        assert!(!valid_continue_action(
            "continue",
            &format!("/gal pipeline <prompt> from {task} --phase test")
        ));
    }

    #[test]
    fn stop_vocabulary_prefixes_map_to_stop_tokens() {
        assert_eq!(
            blocked_reason_stop_token("design-defect:gate"),
            Some("design-defect")
        );
        assert_eq!(
            blocked_reason_stop_token("format-repair:test"),
            Some("format-repair")
        );
        assert_eq!(
            blocked_reason_stop_token("format-repair-exhausted:test"),
            Some("gal-defect")
        );
        assert_eq!(
            blocked_reason_stop_token("executor-failure:audit"),
            Some("gal-defect")
        );
        for other in [
            "retry-limit-exhausted",
            "security-or-protected-path-finding",
            "format-repair",
            "executor-failure",
            "host-checkpoint-pending",
        ] {
            assert_eq!(blocked_reason_stop_token(other), None, "{other}");
        }
    }

    #[test]
    fn stop_vocabulary_gal_defect_reasons_are_closed() {
        assert_eq!(
            GAL_DEFECT_REASONS,
            ["format-repair-exhausted", "executor-failure"]
        );
        assert_eq!(
            gal_defect_reason("format-repair-exhausted:test"),
            Some("format-repair-exhausted")
        );
        assert_eq!(
            gal_defect_reason("executor-failure:fix"),
            Some("executor-failure")
        );
        assert_eq!(gal_defect_reason("format-repair:test"), None);
        assert_eq!(gal_defect_reason("design-defect:gate"), None);
        let tuple = coordinator_stop_tuple("executor-failure:audit").unwrap();
        assert_eq!(tuple.decision, "gal-defect");
        assert_eq!(tuple.reason, "executor-failure");
        assert!(tuple.voluntary_response_authorized);
        assert_eq!(tuple.continue_action, NO_CONTINUE_ACTION);
        let tuple = coordinator_stop_tuple("format-repair:test").unwrap();
        assert_eq!(
            (
                tuple.decision.as_str(),
                tuple.reason.as_str(),
                tuple.voluntary_response_authorized,
                tuple.continue_action.as_str()
            ),
            ("format-repair", "none", false, NO_CONTINUE_ACTION)
        );
        assert!(valid_continue_action("format-repair", NO_CONTINUE_ACTION));
        assert!(valid_continue_action("gal-defect", NO_CONTINUE_ACTION));
    }

    #[test]
    fn stop_vocabulary_archive_dir_maps_reason_to_kind() {
        let task = tid(1);
        assert_eq!(
            stop_archive_dir("scope", &task, "format-repair:test", 0).as_deref(),
            Some(format!(".dev/pipeline/scope/{task}/format-resend/test/attempt-1").as_str())
        );
        assert_eq!(
            stop_archive_dir("scope", &task, "format-repair-exhausted:audit", 1).as_deref(),
            Some(format!(".dev/pipeline/scope/{task}/format-resend/audit/attempt-2").as_str())
        );
        assert_eq!(
            stop_archive_dir("scope", &task, "executor-failure:fix", 2).as_deref(),
            Some(format!(".dev/pipeline/scope/{task}/executor-redispatch/fix/attempt-3").as_str())
        );
        assert_eq!(
            stop_archive_dir("scope", &task, "design-defect:gate", 0),
            None
        );
    }

    #[test]
    fn unified_prompt_size_handback_accepts_the_reason_from_pipeline_at_converge() {
        let task = format!("T-{:02}", 1);
        let head = "0".repeat(40);
        let block = |producer: &str, phase: &str| {
            format!(
                "#### Human Handback — {PROMPT_SIZE_REASON}\n\n\
    - Status: OPEN\n\
    - Reason: {PROMPT_SIZE_REASON}\n\
    - Task: {task}\n\
    - Phase: {phase}\n\
    - Producer: {producer}\n\
    - Producer state: blocked\n\
    - Git HEAD: {head}\n\
    - Next human step: shrink the prompt\n\
    - What to check: prompt size\n\
    - Expected result: at most the runtime limit\n\
    - Pass/fail rule: pass only at or under the limit\n"
            )
        };
        assert_eq!(PROMPT_SIZE_REASON, "prompt-size-exceeded");
        assert!(HUMAN_REASONS.contains(&PROMPT_SIZE_REASON));
        assert_eq!(expected_producer(PROMPT_SIZE_REASON), "PIPELINE");
        let accepts = |producer: &str, phase: &str| {
            valid_human(
                &block(producer, phase),
                PROMPT_SIZE_REASON,
                &task,
                "CONVERGE",
                &head,
            )
        };
        assert!(accepts("PIPELINE", "CONVERGE"));
        assert!(!accepts("CONVERGE", "CONVERGE"));
        assert!(!accepts("PIPELINE", "AUDIT"));
    }

    #[test]
    fn human_handback_parser_accepts_contract_bullets() {
        let task = format!("T-{:02}", 1);
        let head = "0".repeat(40);
        let prompt = format!(
            "#### Human Handback — convergence-human-repair\n\n\
    - Status: OPEN\n\
    - Reason: convergence-human-repair\n\
    - Task: {task}\n\
    - Phase: CONVERGE\n\
    - Producer: CONVERGE\n\
    - Producer state: blocked\n\
    - Git HEAD: {head}\n\
    - Next human step: inspect output\n\
    - What to check: preserved task diff\n\
    - Expected result: explicit owner decision\n\
    - Pass/fail rule: pass only when accepted\n"
        );
        assert!(valid_human(
            &prompt,
            "convergence-human-repair",
            &task,
            "CONVERGE",
            &head,
        ));
    }
}
