//! Screen-rule tests for `manifests/grok.toml` and `manifests/devin.toml`.
//!
//! Both manifests come from the maintained upstream set as they are, but for
//! Grok's two progress rules, which read the OSC 9;4 payload as ThinkTerm
//! keeps it: Grok sends "4;1;-1" while busy and "4;0;0" when idle, which
//! the terminal parses and keeps as "4;1;0" and "4;0".

mod tests {
    use crate::agent_status::engine::{
        evaluate, manifest_id_for_alias, DetectionInput, ScreenVerdict,
    };
    use thinkterm_proto::AgentState;

    fn eval(agent: &str, screen: &str, title: &str, progress: &str) -> ScreenVerdict {
        evaluate(
            agent,
            &DetectionInput {
                screen,
                osc_title: title,
                osc_progress: progress,
            },
        )
    }

    fn state(verdict: ScreenVerdict) -> Option<AgentState> {
        match verdict {
            ScreenVerdict::State(state) => Some(state),
            _ => None,
        }
    }

    #[test]
    fn both_are_known_by_their_names() {
        assert_eq!(manifest_id_for_alias("grok").as_deref(), Some("grok"));
        assert_eq!(manifest_id_for_alias("grok-build").as_deref(), Some("grok"));
        assert_eq!(manifest_id_for_alias("devin").as_deref(), Some("devin"));
        assert_eq!(manifest_id_for_alias("devin-cli").as_deref(), Some("devin"));
    }

    /// The payload as the terminal keeps it, from what Grok sends.
    fn progress(raw: &str) -> String {
        let parsed = termwiz::escape::osc::OperatingSystemCommand::parse(&[
            b"9".as_slice(),
            b"4",
            raw.split(';').nth(1).unwrap().as_bytes(),
            raw.split(';').nth(2).unwrap_or("").as_bytes(),
        ]);
        match parsed {
            termwiz::escape::osc::OperatingSystemCommand::ConEmuProgress(
                termwiz::escape::osc::Progress::SetPercentage(p),
            ) => format!("4;1;{p}"),
            termwiz::escape::osc::OperatingSystemCommand::ConEmuProgress(
                termwiz::escape::osc::Progress::None,
            ) => "4;0".to_string(),
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn grok_progress_reads_as_the_terminal_keeps_it() {
        let busy = progress("4;1;-1");
        let idle = progress("4;0;0");
        assert_eq!((busy.as_str(), idle.as_str()), ("4;1;0", "4;0"));
        // A title that says nothing of the turn: the progress decides.
        assert_eq!(
            state(eval("grok", "", "grok", &busy)),
            Some(AgentState::Working)
        );
        assert_eq!(state(eval("grok", "", "", &idle)), Some(AgentState::Idle));
    }

    #[test]
    fn grok_title_and_dialogs() {
        assert_eq!(
            state(eval("grok", "", "⠧ Thinking - grok", "")),
            Some(AgentState::Working)
        );
        assert_eq!(
            state(eval("grok", "", "my-session - grok", "")),
            Some(AgentState::Idle)
        );
        // A permission prompt outranks the spinner it keeps running.
        assert_eq!(
            state(eval("grok", "", "⚠ Action Required ⠧ - grok", "4;1;0")),
            Some(AgentState::Blocked)
        );
        let dialog = "Run this command?\n┃  1 (●) Yes, proceed\n┃  2 (○) No, reject\n";
        assert_eq!(
            state(eval("grok", dialog, "", "")),
            Some(AgentState::Blocked)
        );
    }

    #[test]
    fn devin_footers() {
        let working = "  ⠋ running tools\n  esc to interrupt\n";
        assert_eq!(
            state(eval("devin", working, "", "")),
            Some(AgentState::Working)
        );
        let asking = "Run `rm -rf build`?\n approve once\n select  confirm  esc cancel\n";
        assert_eq!(
            state(eval("devin", asking, "", "")),
            Some(AgentState::Blocked)
        );
        let idle = "❭ \ncontext: 12% used\n";
        assert_eq!(state(eval("devin", idle, "", "")), Some(AgentState::Idle));
    }
}
