use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SessionType {
    Wayland,
    X11,
}

impl SessionType {
    pub fn parse(value: &str) -> Option<SessionType> {
        match value {
            "wayland" => Some(SessionType::Wayland),
            "x11" => Some(SessionType::X11),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SessionType::Wayland => "wayland",
            SessionType::X11 => "x11",
        }
    }

    pub fn default_wm(self) -> &'static str {
        match self {
            SessionType::Wayland => "satuk-wayland",
            SessionType::X11 => "satuk-x11",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureOutcome {
    Abort,
    #[serde(rename = "exit-3")]
    ExitNotReady,
    Degrade,
    Recover,
    Continue,
}

#[derive(Debug, Serialize)]
pub struct StagePlan {
    pub stage: &'static str,
    pub timeout_ms: Option<u64>,
    pub on_failure: FailureOutcome,
}

#[derive(Debug, Serialize)]
pub struct SessionPlan {
    pub session: &'static str,
    pub stages: Vec<StagePlan>,
}

pub fn build(session_type: SessionType, ready_timeout_ms: u64) -> SessionPlan {
    SessionPlan {
        session: session_type.as_str(),
        stages: vec![
            StagePlan {
                stage: "wm",
                timeout_ms: Some(1000),
                on_failure: FailureOutcome::Abort,
            },
            StagePlan {
                stage: "ready-wait",
                timeout_ms: Some(ready_timeout_ms),
                on_failure: FailureOutcome::ExitNotReady,
            },
            StagePlan {
                stage: "shell",
                timeout_ms: Some(1000),
                on_failure: FailureOutcome::Degrade,
            },
            StagePlan {
                stage: "probe",
                timeout_ms: Some(1000),
                on_failure: FailureOutcome::Recover,
            },
            StagePlan {
                stage: "autostart",
                timeout_ms: Some(60_000),
                on_failure: FailureOutcome::Continue,
            },
            StagePlan {
                stage: "ready",
                timeout_ms: None,
                on_failure: FailureOutcome::Abort,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_type_parses_both_backends() {
        assert_eq!(SessionType::parse("wayland"), Some(SessionType::Wayland));
        assert_eq!(SessionType::parse("x11"), Some(SessionType::X11));
        assert_eq!(SessionType::parse("plasma"), None);
        assert_eq!(SessionType::Wayland.as_str(), "wayland");
        assert_eq!(SessionType::X11.default_wm(), "satuk-x11");
    }

    #[test]
    fn plan_lists_the_stages_in_order() {
        let plan = build(SessionType::Wayland, 15_000);
        let names: Vec<&str> = plan.stages.iter().map(|stage| stage.stage).collect();
        assert_eq!(
            names,
            ["wm", "ready-wait", "shell", "probe", "autostart", "ready"]
        );
        assert_eq!(plan.session, "wayland");
        assert_eq!(plan.stages[1].timeout_ms, Some(15_000));
        assert_eq!(plan.stages[1].on_failure, FailureOutcome::ExitNotReady);
        assert_eq!(plan.stages[3].on_failure, FailureOutcome::Recover);
        assert_eq!(plan.stages[5].timeout_ms, None);
    }

    #[test]
    fn plan_serializes_as_json() {
        let plan = build(SessionType::X11, 2500);
        let value: serde_json::Value = serde_json::to_value(&plan).expect("serialize plan");
        assert_eq!(value["session"], "x11");
        assert_eq!(value["stages"][0]["stage"], "wm");
        assert_eq!(value["stages"][1]["timeout_ms"], 2500);
        assert_eq!(value["stages"][1]["on_failure"], "exit-3");
        assert_eq!(value["stages"][4]["on_failure"], "continue");
        assert_eq!(value["stages"][5]["timeout_ms"], serde_json::Value::Null);
    }
}
