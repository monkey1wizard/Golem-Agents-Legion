//! The pin that a passing preflight leaves in its receipt: the host, the dispatch mode and
//! the run identity that every later command of the run must agree with. This module parses
//! the receipt text. It reads no file.

use dispatch::host_session::HostKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchMode {
    Routed,
    HostSubagent,
}

impl DispatchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Routed => "routed",
            Self::HostSubagent => "host-subagent",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreflightPin {
    pub host: Option<String>,
    pub dispatch_mode: DispatchMode,
    pub run_id: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PinError {
    Missing,
    Unparseable,
}

pub fn parse_pin_text(text: &str) -> Result<PreflightPin, PinError> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
    };
    let host = match field("host") {
        Some("none") => None,
        Some(v) if HostKind::parse(v).is_some() => Some(v.to_string()),
        _ => return Err(PinError::Unparseable),
    };
    let dispatch_mode = match field("dispatch_mode") {
        Some("routed") => DispatchMode::Routed,
        Some("host-subagent") => DispatchMode::HostSubagent,
        _ => return Err(PinError::Unparseable),
    };
    let run_id = field("run_id")
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .ok_or(PinError::Unparseable)?
        .to_string();
    if dispatch_mode == DispatchMode::HostSubagent && host.is_none() {
        return Err(PinError::Unparseable);
    }
    Ok(PreflightPin {
        host,
        dispatch_mode,
        run_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_is_parsed_from_the_three_receipt_lines() {
        let pin = parse_pin_text("host: none\ndispatch_mode: routed\nrun_id: 17-42\n");
        assert_eq!(
            pin,
            Ok(PreflightPin {
                host: None,
                dispatch_mode: DispatchMode::Routed,
                run_id: "17-42".into(),
            })
        );
        assert_eq!(DispatchMode::HostSubagent.as_str(), "host-subagent");
    }

    #[test]
    fn a_host_subagent_pin_without_a_host_is_refused() {
        assert_eq!(
            parse_pin_text("host: none\ndispatch_mode: host-subagent\nrun_id: 17-42\n"),
            Err(PinError::Unparseable)
        );
        assert_eq!(
            parse_pin_text("host: none\ndispatch_mode: routed\nrun_id: 17_42\n"),
            Err(PinError::Unparseable)
        );
    }

    #[test]
    fn a_pin_with_a_host_and_a_malformed_run_id_is_refused() {
        assert_eq!(
            parse_pin_text("host: claude\ndispatch_mode: host-subagent\nrun_id: 17-42\n"),
            Ok(PreflightPin {
                host: Some("claude".into()),
                dispatch_mode: DispatchMode::HostSubagent,
                run_id: "17-42".into(),
            })
        );
        assert_eq!(
            parse_pin_text("host: nobody\ndispatch_mode: routed\nrun_id: 17-42\n"),
            Err(PinError::Unparseable)
        );
        assert_eq!(parse_pin_text(""), Err(PinError::Unparseable));
    }
}
