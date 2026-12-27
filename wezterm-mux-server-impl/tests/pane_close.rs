#![cfg(any(target_os = "macos", target_os = "linux"))]

use anyhow::{bail, ensure, Context, Result};
use codec::{DecodedPdu, Pdu};
use mux::domain::{Domain, LocalDomain};
use mux::pane::CloseReason;
use mux::Mux;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wezterm_mux_server_impl::sessionhandler::{ConnectionPeer, PduSender, SessionHandler};

struct Client {
    handler: SessionHandler,
    replies: smol::channel::Receiver<DecodedPdu>,
}

impl Client {
    fn send(&mut self, serial: u64, pdu: Pdu) -> Result<()> {
        let mut bytes = vec![];
        pdu.encode(&mut bytes, serial)?;
        self.handler.process_one(Pdu::decode(bytes.as_slice())?);
        Ok(())
    }

    async fn call(&mut self, pdu: Pdu) -> Result<Pdu> {
        self.send(1, pdu)?;
        self.reply(1).await
    }

    async fn reply(&self, serial: u64) -> Result<Pdu> {
        loop {
            let reply = self.replies.recv().await?;
            if reply.serial == serial {
                return Ok(reply.pdu);
            }
        }
    }
}

async fn until(test: impl Fn() -> bool) -> Result<()> {
    for _ in 0..200 {
        if test() {
            return Ok(());
        }
        smol::Timer::after(Duration::from_millis(25)).await;
    }
    bail!("the shell never reached the expected state")
}

async fn scenario() -> Result<()> {
    let mux = Mux::get();
    let (tx, replies) = smol::channel::unbounded();
    let handler = SessionHandler::for_peer(
        PduSender::new(move |pdu| {
            let mut bytes = vec![];
            pdu.pdu.encode(&mut bytes, pdu.serial)?;
            tx.try_send(Pdu::decode(bytes.as_slice())?)?;
            Ok(())
        }),
        ConnectionPeer::Local,
    );
    let mut client = Client { handler, replies };
    let caller = mux::client::generate_client_id();
    client
        .call(Pdu::SetClientId(codec::SetClientId {
            client_id: caller.clone(),
            is_proxy: false,
        }))
        .await?;
    client
        .call(Pdu::EnsureThinkTermThread(codec::EnsureThinkTermThread {
            preferred_thread_id: None,
            size: wezterm_term::TerminalSize::default(),
        }))
        .await?;
    let shell = mux
        .iter_panes()
        .into_iter()
        .find(|p| !p.is_page())
        .context("initial shell")?;
    let first = shell.pane_id();
    let (_, _, tab) = mux.resolve_pane_id(first).context("initial tab")?;
    // A directly owned terminal uses the configured process names for
    // all three gestures. No shell integration or prompt marks are needed.
    let exempt = || {
        shell.can_close_without_prompting(CloseReason::Pane)
            && mux
                .get_tab(tab)
                .unwrap()
                .can_close_without_prompting(CloseReason::Tab)
            && shell.can_close_without_prompting(CloseReason::Window)
    };
    until(exempt).await.context("plain shell")?;
    shell.writer().write_all(b"cat\n")?;
    let in_front = || {
        shell
            .foreground_process_group()
            .is_some_and(|group| Some(group) != shell.root_process_id())
    };
    until(in_front).await.context("foreground program")?;
    ensure!(!shell.can_close_without_prompting(CloseReason::Pane));
    ensure!(!mux
        .get_tab(tab)
        .unwrap()
        .can_close_without_prompting(CloseReason::Tab));
    ensure!(!shell.can_close_without_prompting(CloseReason::Window));
    let mut cfg = (*config::configuration()).clone();
    cfg.skip_close_confirmation_for_processes_named
        .push("cat".into());
    config::use_this_configuration(cfg);
    until(exempt).await.context("exempt non-shell program")?;
    shell.writer().write_all(b"\x04")?;
    until(|| !in_front())
        .await
        .context("foreground program exited")?;

    // A background spawn waiting on the main thread must still be refused
    // after either the caller's registration or the Handoff owner changes.
    let background = || {
        Pdu::SpawnBackgroundPaneInStack(codec::SpawnBackgroundPaneInStack {
            server_id: mux.runtime_server_id().to_owned(),
            pane_id: first,
            command: None,
            command_dir: None,
        })
    };
    client.send(10, background())?;
    client.send(
        8,
        Pdu::SetClientId(codec::SetClientId {
            client_id: caller.clone(),
            is_proxy: false,
        }),
    )?;
    ensure!(matches!(client.reply(10).await?, Pdu::ErrorResponse(_)));
    ensure!(mux.get_pane(first).is_some());

    let grid = mux::FrontendViewport::CellGrid {
        size: mux.get_tab(tab).unwrap().get_size(),
    };
    mux.set_client_viewport(&caller, tab, grid.clone())?;
    mux.set_frontend_access_mode(&caller, mux::FrontendAccessMode::Handoff, tab, grid.clone())?;
    let other_client = Arc::new(mux::client::generate_client_id());
    let registration = mux.register_client(Arc::clone(&other_client));
    client.send(11, background())?;
    mux.claim_registered_client_viewport(&other_client, registration, tab, grid.clone())?;
    ensure!(!mux.client_has_frontend_access(&caller));
    ensure!(matches!(client.reply(11).await?, Pdu::ErrorResponse(_)));
    ensure!(mux.get_tab(tab).unwrap().iter_all_panes().len() == 1);
    ensure!(mux.get_pane(first).is_some());
    mux.claim_local_frontend_viewport(&caller, tab, grid)?;
    mux.unregister_client(&other_client, registration);
    Ok(())
}

#[test]
fn local_close_exemptions_and_stack_spawn_ownership() {
    // This test owns its process, mux and shells.
    let home = tempfile::Builder::new()
        .prefix("tt-close-")
        .tempdir_in("/tmp")
        .unwrap();
    for key in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        std::env::set_var(key, home.path());
    }
    std::env::remove_var("SSH_AUTH_SOCK");
    config::designate_this_as_the_main_thread();
    config::use_test_configuration();
    let mut cfg = (*config::configuration()).clone();
    cfg.mux_enable_ssh_agent = false;
    cfg.skip_close_confirmation_for_processes_named = vec!["bash".into()];
    cfg.default_prog = Some(vec!["/bin/bash".into(), "--norc".into()]);
    config::use_this_configuration(cfg);
    let local: Arc<dyn Domain> = Arc::new(LocalDomain::new("local").unwrap());
    let mux = Arc::new(Mux::new(Some(local)));
    Mux::set_mux(&mux);
    let executor = promise::spawn::SimpleExecutor::new();
    let result = Arc::new(Mutex::new(None));
    let completed = result.clone();
    promise::spawn::spawn(async move {
        let outcome = smol::future::or(scenario(), async {
            smol::Timer::after(Duration::from_secs(30)).await;
            bail!("timed out testing pane policy")
        })
        .await;
        *completed.lock().unwrap() = Some(outcome);
    })
    .detach();
    while result.lock().unwrap().is_none() {
        executor.tick().unwrap();
    }
    for pane in mux.iter_panes() {
        mux.remove_pane(pane.pane_id());
    }
    result.lock().unwrap().take().unwrap().unwrap();
}
