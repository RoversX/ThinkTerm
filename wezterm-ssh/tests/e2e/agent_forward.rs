use crate::sshd::*;
use portable_pty::{MasterPty, PtySize};
use rstest::*;
use std::io::Read;
use wezterm_ssh::{Config, Session, SessionEvent};

#[fixture]
async fn session_with_agent_forward(
    #[future]
    #[with({ let mut config = Config::new(); config.set_option("forwardagent", "yes"); config })]
    session: SessionWithSshd,
) -> SessionWithSshd {
    session.await
}

#[rstest]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn ssh_add_should_be_able_to_list_identities_with_agent_forward(
    #[future] session_with_agent_forward: SessionWithSshd,
) {
    if !sshd_available() {
        return;
    }
    smol::block_on(async {
        let session: SessionWithSshd = session_with_agent_forward.await;

        let (pty, _child_process) = session
            .request_pty("dumb", PtySize::default(), Some("ssh-add -l"), None)
            .await
            .unwrap();
        let mut reader = pty.try_clone_reader().unwrap();
        let mut output: String = String::new();
        reader.read_to_string(&mut output).unwrap();
        assert_eq!(output, "The agent has no identities.\r\n");
    })
}

/// ThinkTerm: a session with `config` as it is, signed in with the key the
/// server takes.
async fn connect(config: wezterm_ssh::ConfigMap) -> Session {
    let (session, events) = Session::connect(config).unwrap();
    while let Ok(event) = events.recv().await {
        match event {
            SessionEvent::HostVerify(verify) => verify.answer(true).await.unwrap(),
            SessionEvent::Authenticate(auth) => {
                let answers = vec![String::new(); auth.prompts.len()];
                auth.answer(answers).await.unwrap();
            }
            SessionEvent::Authenticated => break,
            SessionEvent::Error(err) | SessionEvent::AuthenticationRefused(err) => {
                panic!("{}", err)
            }
            SessionEvent::HostVerificationFailed(failed) => panic!("{}", failed),
            SessionEvent::Banner(_) => {}
        }
    }
    session
}

/// ThinkTerm: what `ssh-add -l` says on the server.
async fn agent_listing(session: &Session) -> String {
    let (pty, _child_process) = session
        .request_pty("dumb", PtySize::default(), Some("ssh-add -l"), None)
        .await
        .unwrap();
    let mut reader = pty.try_clone_reader().unwrap();
    let mut output = String::new();
    reader.read_to_string(&mut output).unwrap();
    output
}

/// ThinkTerm: an agent is forwarded however ssh would take `ForwardAgent`
/// to ask for one: yes in any case, true, or the agent's socket itself.
#[rstest]
#[case::capitalised("Yes")]
#[case::true_("true")]
#[case::the_socket("<agent socket>")]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn agent_forward_happens_however_ssh_would_take_it(#[case] value: &str) {
    if !sshd_available() {
        return;
    }
    let sshd = Sshd::spawn(Default::default()).unwrap();
    let mut config = sshd.client_config(&Config::new());
    let socket = sshd.agent_sock().display().to_string();
    config.insert(
        "forwardagent".into(),
        value.replace("<agent socket>", &socket),
    );
    smol::block_on(async {
        let session = connect(config).await;
        assert_eq!(
            agent_listing(&session).await,
            "The agent has no identities.\r\n"
        );
    })
}

/// ThinkTerm: with `IdentityAgent none` there is no agent to forward, so
/// the server is not told of one.
#[rstest]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn no_agent_is_forwarded_with_identity_agent_none() {
    if !sshd_available() {
        return;
    }
    let sshd = Sshd::spawn(Default::default()).unwrap();
    let mut config = sshd.client_config(&Config::new());
    config.insert("identityagent".into(), "none".into());
    config.insert("forwardagent".into(), "yes".into());
    smol::block_on(async {
        let session = connect(config).await;
        assert_eq!(
            agent_listing(&session).await,
            "Could not open a connection to your authentication agent.\r\n"
        );
    })
}

#[rstest]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn no_agent_forward_should_happen_when_disabled(#[future] session: SessionWithSshd) {
    if !sshd_available() {
        return;
    }
    smol::block_on(async {
        let session: SessionWithSshd = session.await;

        let (pty, _child_process) = session
            .request_pty("dumb", PtySize::default(), Some("ssh-add -l"), None)
            .await
            .unwrap();
        let mut reader = pty.try_clone_reader().unwrap();
        let mut output: String = String::new();
        reader.read_to_string(&mut output).unwrap();
        assert_eq!(
            output,
            "Could not open a connection to your authentication agent.\r\n"
        );
    })
}
