//! The identity lines a deterministic gate writes beside its evidence, and the reader of those
//! lines. Checking the identity against the running executable is the caller's part, because it
//! needs the execution lane of the process.

/// Identity recorded beside deterministic gate evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptEnvelope {
    pub binding_scope: String,
    pub execution_binding_sha256: String,
    pub executable_path: String,
    pub executable_sha256: String,
    pub plan_scope: Option<String>,
    pub coordinator_path: Option<String>,
    /// The success handoff that stands in for a coordinator whose live scope is gone.
    pub success_handoff: Option<String>,
    /// Set when the executable that writes the receipt is a newer generation than the one that
    /// ended the pipeline.
    pub rebind: Option<ReceiptRebind>,
}

/// The only allowed `rebind_source`: a rebind that the success handoff of a retired run verified.
pub const REBIND_SOURCE_RETIRED_HANDOFF: &str = "retired-handoff";

/// The executable that ended the pipeline and the newer one that a receipt was written with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptRebind {
    pub source: String,
    pub from_executable_path: String,
    pub from_executable_sha256: String,
    pub to_executable_path: String,
    pub to_executable_sha256: String,
}

const REBIND_KEYS: [&str; 5] = [
    "rebind_source",
    "rebind_from_executable_path",
    "rebind_from_executable_sha256",
    "rebind_to_executable_path",
    "rebind_to_executable_sha256",
];

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn render_receipt_envelope(envelope: &ReceiptEnvelope) -> String {
    let citation = envelope
        .success_handoff
        .as_ref()
        .map(|digest| format!("success_handoff_sha256: {digest}\n"))
        .unwrap_or_default();
    // No rebind renders no line, so such a receipt keeps its earlier bytes.
    let rebind = envelope
        .rebind
        .as_ref()
        .map(|rebind| {
            let values = [
                &rebind.source,
                &rebind.from_executable_path,
                &rebind.from_executable_sha256,
                &rebind.to_executable_path,
                &rebind.to_executable_sha256,
            ];
            REBIND_KEYS
                .iter()
                .zip(values)
                .map(|(key, value)| format!("{key}: {value}\n"))
                .collect::<String>()
        })
        .unwrap_or_default();
    format!(
        "binding_scope: {}\nexecution_binding_sha256: {}\nexecutable_path: {}\nexecutable_sha256: {}\n{}{citation}{rebind}",
        envelope.binding_scope,
        envelope.execution_binding_sha256,
        envelope.executable_path,
        envelope.executable_sha256,
        match (&envelope.plan_scope, &envelope.coordinator_path) {
            (Some(scope), Some(path)) => format!("plan_scope: {scope}\ncoordinator_path: {path}\n"),
            _ => String::new(),
        }
    )
}

pub fn parse_receipt_envelope(text: &str) -> Result<ReceiptEnvelope, String> {
    let fields: Vec<_> = [
        "binding_scope",
        "execution_binding_sha256",
        "executable_path",
        "executable_sha256",
        "plan_scope",
        "coordinator_path",
        "success_handoff_sha256",
    ]
    .into_iter()
    .chain(REBIND_KEYS)
    .map(|key| {
        let values: Vec<_> = text
            .lines()
            .filter_map(|line| line.strip_prefix(&format!("{key}: ")).map(str::trim))
            .collect();
        if values.len() > 1 {
            return Err(format!("duplicate receipt field {key}"));
        }
        Ok(values.first().copied())
    })
    .collect::<Result<_, _>>()?;
    let required = |index: usize, name: &str| {
        fields[index]
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("receipt missing or empty {name}"))
    };
    let binding_scope = required(0, "binding_scope")?.to_string();
    let execution_binding_sha256 = required(1, "execution_binding_sha256")?.to_string();
    let executable_path = required(2, "executable_path")?.to_string();
    let executable_sha256 = required(3, "executable_sha256")?.to_string();
    let plan_scope = fields[4].map(str::to_string);
    let coordinator_path = fields[5].map(str::to_string);
    let success_handoff = fields[6].map(str::to_string);
    let coordinator = binding_scope.strip_prefix("coordinator:");
    if binding_scope != "standalone" && coordinator.is_none() {
        return Err("invalid receipt binding scope".into());
    }
    if let Some(scope) = coordinator {
        if scope.is_empty()
            || plan_scope.as_deref() != Some(scope)
            || coordinator_path.as_deref().unwrap_or("").is_empty()
        {
            return Err("malformed receipt scope envelope".into());
        }
    } else if plan_scope.is_some() || coordinator_path.is_some() {
        return Err("standalone receipt has coordinator fields".into());
    }
    if execution_binding_sha256.len() != 64
        || !execution_binding_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
        || executable_sha256.len() != 64
        || !executable_sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("malformed receipt digest".into());
    }
    let rebind = match fields[7..] {
        [None, None, None, None, None] => None,
        [Some(source), Some(from_path), Some(from_sha256), Some(to_path), Some(to_sha256)] => {
            if source != REBIND_SOURCE_RETIRED_HANDOFF {
                return Err(format!("unknown receipt rebind_source {source}"));
            }
            if from_path.is_empty()
                || to_path.is_empty()
                || !is_sha256(from_sha256)
                || !is_sha256(to_sha256)
            {
                return Err("malformed receipt rebind".into());
            }
            Some(ReceiptRebind {
                source: source.to_string(),
                from_executable_path: from_path.to_string(),
                from_executable_sha256: from_sha256.to_string(),
                to_executable_path: to_path.to_string(),
                to_executable_sha256: to_sha256.to_string(),
            })
        }
        _ => return Err("receipt rebind lines are incomplete".into()),
    };
    Ok(ReceiptEnvelope {
        binding_scope,
        execution_binding_sha256,
        executable_path,
        executable_sha256,
        plan_scope,
        coordinator_path,
        success_handoff,
        rebind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope() -> ReceiptEnvelope {
        ReceiptEnvelope {
            binding_scope: "coordinator:plan".into(),
            execution_binding_sha256: "a".repeat(64),
            executable_path: "C:/repo/target/gal-pipeline/bin/b/gal.exe".into(),
            executable_sha256: "b".repeat(64),
            plan_scope: Some("plan".into()),
            coordinator_path: Some("C:/repo/.dev/pipeline/plan/coordinator.json".into()),
            success_handoff: Some("c".repeat(64)),
            rebind: None,
        }
    }

    fn rebind() -> ReceiptRebind {
        ReceiptRebind {
            source: REBIND_SOURCE_RETIRED_HANDOFF.into(),
            from_executable_path: "C:/repo/target/gal-pipeline/bin/d/gal.exe".into(),
            from_executable_sha256: "d".repeat(64),
            to_executable_path: "C:/repo/target/gal-pipeline/bin/b/gal.exe".into(),
            to_executable_sha256: "b".repeat(64),
        }
    }

    #[test]
    fn envelope_without_rebind_renders_the_earlier_bytes() {
        let expected = format!(
            "binding_scope: coordinator:plan\nexecution_binding_sha256: {}\nexecutable_path: C:/repo/target/gal-pipeline/bin/b/gal.exe\nexecutable_sha256: {}\nplan_scope: plan\ncoordinator_path: C:/repo/.dev/pipeline/plan/coordinator.json\nsuccess_handoff_sha256: {}\n",
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(64)
        );
        assert_eq!(render_receipt_envelope(&envelope()), expected);
        assert_eq!(parse_receipt_envelope(&expected).unwrap(), envelope());
    }

    #[test]
    fn envelope_rebind_round_trips_all_five_lines() {
        let mut rebound = envelope();
        rebound.rebind = Some(rebind());
        let text = render_receipt_envelope(&rebound);
        assert!(text.starts_with(&render_receipt_envelope(&envelope())));
        for key in REBIND_KEYS {
            assert_eq!(text.matches(&format!("{key}: ")).count(), 1, "{key}");
        }
        assert_eq!(parse_receipt_envelope(&text).unwrap(), rebound);
    }

    #[test]
    fn envelope_rebind_refuses_a_partial_set_or_unknown_source() {
        let mut rebound = envelope();
        rebound.rebind = Some(rebind());
        let text = render_receipt_envelope(&rebound);
        for key in REBIND_KEYS {
            let partial: String = text
                .lines()
                .filter(|line| !line.starts_with(&format!("{key}: ")))
                .map(|line| format!("{line}\n"))
                .collect();
            assert_eq!(
                parse_receipt_envelope(&partial).unwrap_err(),
                "receipt rebind lines are incomplete",
                "{key}"
            );
        }
        let unknown = text.replace(
            "rebind_source: retired-handoff",
            "rebind_source: operator-override",
        );
        assert_eq!(
            parse_receipt_envelope(&unknown).unwrap_err(),
            "unknown receipt rebind_source operator-override"
        );
        let short = text.replace(
            &format!("rebind_to_executable_sha256: {}", "b".repeat(64)),
            "rebind_to_executable_sha256: b",
        );
        assert_eq!(
            parse_receipt_envelope(&short).unwrap_err(),
            "malformed receipt rebind"
        );
    }
}
