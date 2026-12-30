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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<&'static str>,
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
                outcome: None,
            },
            StagePlan {
                stage: "ready-wait",
                timeout_ms: Some(ready_timeout_ms),
                on_failure: FailureOutcome::ExitNotReady,
                outcome: None,
            },
            StagePlan {
                stage: "shell",
                timeout_ms: Some(1000),
                on_failure: FailureOutcome::Degrade,
                outcome: None,
            },
            StagePlan {
                stage: "probe",
                timeout_ms: Some(2000),
                on_failure: FailureOutcome::Recover,
                outcome: None,
            },
            StagePlan {
                stage: "autostart",
                timeout_ms: Some(60_000),
                on_failure: FailureOutcome::Continue,
                outcome: None,
            },
            StagePlan {
                stage: "ready",
                timeout_ms: None,
                on_failure: FailureOutcome::Abort,
                outcome: None,
            },
            StagePlan {
                stage: "suspend",
                timeout_ms: None,
                on_failure: FailureOutcome::Continue,
                outcome: None,
            },
        ],
    }
}

pub fn with_dry_run_outcomes(
    mut plan: SessionPlan,
    probe: &'static str,
    suspend: &'static str,
) -> SessionPlan {
    for stage in &mut plan.stages {
        match stage.stage {
            "probe" => stage.outcome = Some(probe),
            "suspend" => stage.outcome = Some(suspend),
            _ => {}
        }
    }
    plan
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
            [
                "wm",
                "ready-wait",
                "shell",
                "probe",
                "autostart",
                "ready",
                "suspend"
            ]
        );
        assert_eq!(plan.session, "wayland");
        assert_eq!(plan.stages[1].timeout_ms, Some(15_000));
        assert_eq!(plan.stages[1].on_failure, FailureOutcome::ExitNotReady);
        assert_eq!(plan.stages[3].on_failure, FailureOutcome::Recover);
        assert_eq!(plan.stages[5].timeout_ms, None);
        assert_eq!(plan.stages[6].timeout_ms, None);
        assert_eq!(plan.stages[6].on_failure, FailureOutcome::Continue);
        assert!(
            plan.stages.iter().all(|stage| stage.outcome.is_none()),
            "a bare plan carries no dry-run outcomes"
        );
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
        assert_eq!(value["stages"][6]["stage"], "suspend");
        assert!(value["stages"][0].get("outcome").is_none());
    }

    #[test]
    fn dry_run_outcomes_annotate_only_probe_and_suspend() {
        let plan = with_dry_run_outcomes(build(SessionType::Wayland, 15_000), "ping", "degraded");
        let value: serde_json::Value = serde_json::to_value(&plan).expect("serialize plan");
        assert_eq!(value["stages"][3]["outcome"], "ping");
        assert_eq!(value["stages"][6]["outcome"], "degraded");
        assert!(value["stages"][0].get("outcome").is_none());
        assert!(value["stages"][5].get("outcome").is_none());
        let empty = with_dry_run_outcomes(build(SessionType::X11, 1_000), "unavailable", "ready");
        let probe = empty
            .stages
            .iter()
            .find(|stage| stage.stage == "probe")
            .expect("probe stage");
        assert_eq!(probe.outcome, Some("unavailable"));
    }
}
