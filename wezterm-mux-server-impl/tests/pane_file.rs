#![cfg(unix)]
//! A file on the machine a pane runs on, as a client fetches it to open a
//! terminal link that names it: slice by slice, each saying which file it
//! is, and only a regular file -- a FIFO is turned away at once.

use anyhow::{bail, Context, Result};
use codec::{DecodedPdu, Pdu, ReadPaneFile, SetClientId};
use mux::domain::{Domain, LocalDomain};
use mux::Mux;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thinkterm_proto::file::MAX_SLICE;
use wezterm_mux_server_impl::sessionhandler::{ConnectionPeer, PduSender, SessionHandler};

struct Client {
    handler: SessionHandler,
    replies: smol::channel::Receiver<DecodedPdu>,
    serial: u64,
}

impl Client {
    fn new() -> Self {
        let (tx, replies) = smol::channel::unbounded();
        Self {
            handler: SessionHandler::for_peer(
                PduSender::new(move |pdu| {
                    let mut bytes = vec![];
                    pdu.pdu.encode(&mut bytes, pdu.serial)?;
                    tx.try_send(Pdu::decode(bytes.as_slice())?)?;
                    Ok(())
                }),
                ConnectionPeer::Local,
            ),
            replies,
            serial: 0,
        }
    }

    async fn call(&mut self, pdu: Pdu) -> Result<Pdu> {
        self.serial += 1;
        let mut bytes = vec![];
        pdu.encode(&mut bytes, self.serial)?;
        self.handler.process_one(Pdu::decode(bytes.as_slice())?);
        loop {
            let response = self.replies.recv().await?;
            if response.serial == self.serial {
                return Ok(response.pdu);
            }
        }
    }

    async fn read(&mut self, pane_id: usize, path: &std::path::Path, offset: u64) -> Result<Pdu> {
        self.call(Pdu::ReadPaneFile(ReadPaneFile {
            pane_id,
            path: path.to_string_lossy().into_owned(),
            host: None,
            offset,
            length: MAX_SLICE,
        }))
        .await
    }
}

async fn scenario(dir: std::path::PathBuf) -> Result<()> {
    let mux = Mux::get();
    let mut client = Client::new();
    client
        .call(Pdu::SetClientId(SetClientId {
            client_id: mux::client::generate_client_id(),
            is_proxy: false,
        }))
        .await?;
    client
        .call(Pdu::EnsureThinkTermThread(codec::EnsureThinkTermThread {
            preferred_thread_id: None,
            size: wezterm_term::TerminalSize::default(),
        }))
        .await?;
    let terminal = mux
        .iter_panes()
        .into_iter()
        .find(|pane| !pane.is_page())
        .context("the Thread opened with a shell")?
        .pane_id();

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        // The terminal still reports Home. The shell changed directories
        // without another OSC 7 or a render poll from the client.
        let work = dir.join("new folder %23");
        std::fs::create_dir(&work)?;
        mux.get_pane(terminal).unwrap().writer().write_all(
            b"printf '\\033]7;file://%s\\007' \"$HOME\"; cd \"$HOME/new folder %23\" && : > ready\n",
        )?;
        while !work.join("ready").exists() {
            smol::Timer::after(Duration::from_millis(10)).await;
        }
        for (server_id, expected) in [
            (mux.runtime_server_id(), work.to_str()),
            ("previous-server", None),
        ] {
            let reply = client
                .call(Pdu::GetPaneWorkingDirectory(codec::GetPaneWorkingDirectory {
                    server_id: server_id.into(),
                    pane_id: terminal,
                }))
                .await?;
            let Pdu::GetPaneWorkingDirectoryResponse(reply) = reply else {
                bail!("the terminal folder lookup failed");
            };
            assert_eq!(reply.pane_id, terminal);
            assert_eq!(reply.directory.as_deref(), expected);
        }
    }

    // Bigger than a slice: two of them, from the same file.
    let picture = dir.join("preview.png");
    let bytes: Vec<u8> = (0..MAX_SLICE as usize + 1000)
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(&picture, &bytes)?;
    let (first, version) = match client.read(terminal, &picture, 0).await? {
        Pdu::ReadPaneFileResponse(slice) => {
            assert_eq!((slice.pane_id, slice.size), (terminal, bytes.len() as u64));
            (slice.data, slice.version)
        }
        other => bail!("unexpected reply {other:?}"),
    };
    assert_eq!(first.len(), MAX_SLICE as usize);
    match client.read(terminal, &picture, first.len() as u64).await? {
        Pdu::ReadPaneFileResponse(slice) => {
            assert_eq!(slice.version, version, "the same file");
            assert_eq!([first, slice.data].concat(), bytes);
        }
        other => bail!("unexpected reply {other:?}"),
    }

    // A FIFO nobody writes to: turned away, not waited on.
    let fifo = dir.join("pipe");
    let name = std::ffi::CString::new(fifo.to_string_lossy().as_bytes())?;
    // SAFETY: a valid NUL-terminated path; mkfifo only reads it.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    match client.read(terminal, &fifo, 0).await? {
        Pdu::ErrorResponse(err) => {
            assert!(err.reason.contains("not a regular file"), "{}", err.reason)
        }
        other => bail!("a FIFO was read: {other:?}"),
    }
    // Nor a folder, nor a pane there is not.
    assert!(matches!(
        client.read(terminal, &dir, 0).await?,
        Pdu::ErrorResponse(_)
    ));
    assert!(matches!(
        client.read(999_999, &picture, 0).await?,
        Pdu::ErrorResponse(_)
    ));
    Ok(())
}

#[test]
fn a_file_on_the_pane_s_machine_is_read_slice_by_slice() {
    // This integration binary has one test and owns its process environment.
    let home = tempfile::Builder::new()
        .prefix("tt-pane-file-")
        .tempdir_in("/tmp")
        .unwrap();
    let path = home.path().canonicalize().unwrap();
    for key in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        std::env::set_var(key, &path);
    }
    std::env::remove_var("SSH_AUTH_SOCK");
    config::use_test_configuration();
    let mut cfg = (*config::configuration()).clone();
    cfg.mux_enable_ssh_agent = false;
    cfg.default_prog = Some(vec!["/bin/sh".into()]);
    config::use_this_configuration(cfg);
    let local: Arc<dyn Domain> = Arc::new(LocalDomain::new("local").unwrap());
    let mux = Arc::new(Mux::new(Some(local)));
    Mux::set_mux(&mux);
    let executor = promise::spawn::SimpleExecutor::new();
    let result = Arc::new(Mutex::new(None));
    let completed = result.clone();
    promise::spawn::spawn(async move {
        let outcome = smol::future::or(scenario(path), async {
            smol::Timer::after(Duration::from_secs(30)).await;
            anyhow::bail!("the file scenario timed out")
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
