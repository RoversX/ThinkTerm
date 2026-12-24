//! What a server says of a pane that another client has just opened is taken
//! in the order it was said, though the first of it has to wait until the
//! pane is known here. A server in this process answers. Nothing is executed
//! on the machine running the test.
use codec::{GetCodecVersionResponse, ListPanesResponse, Pdu, CODEC_VERSION};
use mux::connui::ConnectionUI;
use mux::domain::Domain;
use mux::pane::PaneId;
use mux::renderable::{RenderableDimensions, StableCursorPosition};
use mux::tab::{PaneEntry, PaneNode};
use mux::Mux;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wezterm_client::domain::{ClientDomain, ClientDomainConfig};
use wezterm_term::{Alert, TerminalSize};
use wezterm_uds::{UnixListener, UnixStream};

const PANE: PaneId = 7;
const SIZE: TerminalSize = TerminalSize {
    rows: 24,
    cols: 80,
    pixel_width: 640,
    pixel_height: 384,
    dpi: 96,
};

fn looks(title: &str, cursor_row: isize, seqno: usize) -> Pdu {
    Pdu::GetPaneRenderChangesResponse(codec::GetPaneRenderChangesResponse {
        pane_id: PANE,
        mouse_grabbed: false,
        alt_screen: false,
        keyboard_encoding: Default::default(),
        bracketed_paste: false,
        cursor_position: StableCursorPosition {
            y: cursor_row,
            ..Default::default()
        },
        dimensions: RenderableDimensions {
            cols: SIZE.cols,
            viewport_rows: SIZE.rows,
            scrollback_rows: SIZE.rows,
            ..Default::default()
        },
        dirty_lines: vec![],
        title: title.into(),
        working_dir: None,
        bonus_lines: Vec::new().into(),
        input_serial: None,
        seqno,
    })
}

fn listed(tabs: Vec<PaneNode>) -> Pdu {
    Pdu::ListPanesResponse(ListPanesResponse {
        tab_titles: vec![String::new(); tabs.len()],
        tabs,
        window_titles: Default::default(),
        pane_labels: Default::default(),
        pane_machines: Default::default(),
        pane_pages: Default::default(),
    })
}

fn new_pane() -> PaneNode {
    PaneNode::Leaf(PaneEntry {
        window_id: 1,
        tab_id: 1,
        pane_id: PANE,
        title: String::new(),
        size: SIZE,
        working_dir: None,
        is_active_pane: true,
        is_zoomed_pane: false,
        alt_screen: false,
        workspace: "default".into(),
        cursor_pos: StableCursorPosition::default(),
        physical_top: 0,
        top_row: 0,
        left_col: 0,
        tty_name: None,
    })
}

#[derive(PartialEq)]
enum Stage {
    Attaching,
    Opened,
    Listed,
    Over,
}

fn serve(mut client: UnixStream) -> anyhow::Result<()> {
    let mut stage = Stage::Attaching;
    loop {
        let request = Pdu::decode(&mut client)?;
        let reply = match request.pdu {
            Pdu::GetCodecVersion(_) => Pdu::GetCodecVersionResponse(GetCodecVersionResponse {
                codec_vers: CODEC_VERSION,
                version_string: config::wezterm_version().into(),
                server_id: "fixture".into(),
                executable_path: "/fixture".into(),
                config_file_path: None,
            }),
            Pdu::SetClientId(_) => Pdu::UnitResponse(codec::UnitResponse {}),
            // The test asks for this once it is attached. By then somebody
            // else opens the pane, and its program writes a line.
            Pdu::GetClientList(_) => {
                stage = Stage::Opened;
                looks("first", 1, 1).encode(&mut client, 0)?;
                Pdu::NotifyAlert(codec::NotifyAlert {
                    pane_id: PANE,
                    alert: Alert::SetUserVar {
                        name: "first".into(),
                        value: "heard".into(),
                    },
                })
                .encode(&mut client, 0)?;
                Pdu::GetClientListResponse(codec::GetClientListResponse { clients: vec![] })
            }
            Pdu::ListPanes(_) if stage == Stage::Attaching => listed(vec![]),
            Pdu::ListPanes(_) => {
                stage = Stage::Listed;
                listed(vec![new_pane()])
            }
            // Asked by the resync that brought the pane, which is known to
            // the client by now. The program writes again, and is done.
            Pdu::GetForegroundPrograms(_) if stage == Stage::Listed => {
                stage = Stage::Over;
                looks("last", 5, 2).encode(&mut client, 0)?;
                Pdu::GetForegroundProgramsResponse(codec::GetForegroundProgramsResponse {
                    programs: vec![],
                })
            }
            _ => Pdu::ErrorResponse(codec::ErrorResponse {
                reason: "no snapshot".into(),
            }),
        };
        reply.encode(&mut client, request.serial)?;
    }
}

#[test]
fn a_pane_opened_elsewhere_ends_up_as_it_was_last_described() {
    // A debug build's attach exceeds the stack of libtest's threads.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(watch_a_pane_open)
        .unwrap()
        .join()
        .unwrap();
}

fn watch_a_pane_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sock");
    let listener = UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        let (client, _) = listener.accept().unwrap();
        // Until the client hangs up.
        let _ = serve(client);
    });

    let main_thread = promise::spawn::SimpleExecutor::new();
    let mux = Arc::new(Mux::new(None));
    Mux::set_mux(&mux);
    let domain = Arc::new(ClientDomain::new(ClientDomainConfig::Unix(
        config::UnixDomain {
            name: "fixture".into(),
            socket_path: Some(path),
            no_serve_automatically: true,
            skip_permissions_check: true,
            ..Default::default()
        },
    )));
    mux.add_domain(&(domain.clone() as Arc<dyn Domain>));

    let watched = promise::spawn::spawn(async move {
        domain
            .attach_with_ui(None, ConnectionUI::new_headless())
            .await
            .unwrap();
        let client = domain.connect_client().unwrap();
        client.list_clients().await.unwrap();

        let started = Instant::now();
        let pane = loop {
            let pane = mux.iter_panes().into_iter().find(|pane| {
                pane.get_title() == "last" && pane.copy_user_vars().contains_key("first")
            });
            if let Some(pane) = pane {
                break pane;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the pane never was as last described, with all it was told: {:?}",
                mux.iter_panes()
                    .iter()
                    .map(|pane| (pane.get_title(), pane.copy_user_vars()))
                    .collect::<Vec<_>>()
            );
            smol::Timer::after(Duration::from_millis(5)).await;
        };
        // And nothing older comes after it.
        smol::Timer::after(Duration::from_millis(200)).await;
        assert_eq!(pane.get_title(), "last");
        assert_eq!(pane.get_cursor_position().y, 5);
        domain.perform_detach();
    });
    while !watched.is_finished() {
        main_thread.tick().unwrap();
    }
    Mux::shutdown();
    // A timer that one of its tasks sleeps on may still go off, and the task
    // must not be dropped on the timers' thread.
    std::mem::forget(main_thread);
}
