//! An additional system is a new record. Replacing a pin edits the
//! original one. Neither action continues the session that reported it.

use super::*;
use crate::ssh_host_keys::{fingerprint_lines, Action, Review};
use thinkterm_core::ssh_hosts::{system_id, HostKey};

#[derive(Clone)]
pub(super) struct KeyEdit {
    pub(super) source: ssh_hosts::KeySource,
    received: Option<String>,
    confirmed: Option<String>,
}

impl HostForm {
    /// Entering key review rebuilds the inspector. Preserve unfinished
    /// edits, including half-typed option rows that Save would skip.
    fn has_pending_edits(&self) -> bool {
        let Some(old) = &self.original else {
            return true;
        };
        let field = |idx: usize| self.fields[idx].text();
        self.key_edit.is_some()
            || field(FIELD_NAME) != old.label
            || field(FIELD_HOST) != old.host
            || field(FIELD_PORT) != old.port.map(|p| p.to_string()).unwrap_or_default()
            || field(FIELD_OTHER_ADDRESSES) != old.other_addresses.join(", ")
            || field(FIELD_USER) != old.username.as_deref().unwrap_or_default()
            || field(FIELD_IDENTITY) != old.identity_file.as_deref().unwrap_or_default()
            || field(FIELD_WORKSPACE) != old.default_workspace.as_deref().unwrap_or_default()
            || field(FIELD_MOSH_SERVER) != old.mosh_server_command
            || self.options.len() != old.ssh_options.len()
            || self
                .options
                .iter()
                .any(|(k, v)| old.ssh_options.get(k.text()).map(String::as_str) != Some(v.text()))
            || self.icon != old.icon
            || self.network != old.network
            || self.wireguard_tunnel != old.wireguard_tunnel
            || self.jump_host != old.jump_host
            || self.detect_os != old.detect_os
            || self.use_mosh != old.use_mosh
            || self.multiplexing != old.multiplexing
            || self.quic != old.quic
            || self.files_auto_connect != old.files_auto_connect
            || self.shell_integration != old.shell_integration
            || field(FIELD_PASSWORD)
                != old
                    .password
                    .as_deref()
                    .map(crate::secret::reveal)
                    .unwrap_or_default()
    }

    pub(super) fn entering_fingerprint(&self) -> bool {
        self.key_edit
            .as_ref()
            .is_some_and(|edit| edit.received.is_none())
    }

    fn fingerprint(&self) -> String {
        self.key_edit
            .as_ref()
            .and_then(|edit| edit.received.clone())
            .unwrap_or_else(|| self.fields[FIELD_FINGERPRINT].text().trim().to_string())
    }

    pub(super) fn confirm_key(&mut self) {
        let fingerprint = self.fingerprint();
        if let Some(edit) = self.key_edit.as_mut() {
            if !wezterm_ssh::valid_host_fingerprint(&fingerprint) {
                self.error = Some(crate::i18n::tr("ssh-host-key-invalid"));
                return;
            }
            self.error = None;
            edit.confirmed = Some(fingerprint);
        }
    }

    pub(super) fn checked_key(&self) -> anyhow::Result<Option<HostKey>> {
        let Some(edit) = &self.key_edit else {
            return Ok(None);
        };
        let fingerprint = self.fingerprint();
        if !wezterm_ssh::valid_host_fingerprint(&fingerprint) {
            anyhow::bail!(crate::i18n::tr("ssh-host-key-invalid"));
        }
        if edit.confirmed.as_ref() != Some(&fingerprint) {
            anyhow::bail!(crate::i18n::tr("ssh-host-key-unconfirmed"));
        }
        if self.previous_fingerprint.as_ref() == Some(&fingerprint)
            && self
                .original
                .as_ref()
                .is_none_or(|spec| spec.host_key.is_some())
        {
            anyhow::bail!(crate::i18n::tr("ssh-host-key-duplicate"));
        }
        let system = if let Some(spec) = &self.original {
            system_id(spec)
        } else {
            if self.fields[FIELD_NAME].text().trim().is_empty() {
                anyhow::bail!(crate::i18n::tr("ssh-host-key-name"));
            }
            Some(getrandom::u64().map_err(|_| anyhow::anyhow!("could not allocate a system id"))?)
        };
        HostKey::new(system, &fingerprint).map(Some)
    }
}

impl SshHostsView {
    pub(super) fn can_review_key(&mut self) -> bool {
        if let Some(form) = self.form.as_mut().filter(|form| form.has_pending_edits()) {
            form.error = Some(crate::i18n::tr("ssh-host-key-unsaved"));
            return false;
        }
        true
    }

    pub(super) fn review_key(&mut self, action: Action, review: &Review) {
        if !self.can_review_key() {
            return;
        }
        let Some(spec) = review.source() else { return };
        self.search = TextInputState::new();
        self.refresh();
        if action == Action::Select {
            if let Some((id, _)) = &review.other {
                if let Some(index) = self.filtered.iter().position(|entry| &entry.id == id) {
                    self.close_form();
                    self.select_host(index);
                }
            }
            return;
        }
        self.begin_key_edit(action, &review.id, spec, Some(review.fingerprint.clone()));
    }

    pub(super) fn begin_key_edit(
        &mut self,
        action: Action,
        id: &str,
        mut spec: SshHostSpec,
        received: Option<String>,
    ) {
        let source = ssh_hosts::KeySource::new(id, &spec);
        let previous = match &spec.host_key {
            Some(key) => key.fingerprint(),
            None => crate::ssh_host_logins::last_fingerprint(id),
        };
        match action {
            Action::Add => {
                self.open_new_form();
                self.selection_active = false;
                let form = self.form.as_mut().unwrap();
                // Carry the route only. In particular do not duplicate
                // credentials, workspace, commands or forwarding settings.
                form.fields[FIELD_HOST] = text_input_with(spec.host);
                form.fields[FIELD_PORT] =
                    text_input_with(spec.port.map(|p| p.to_string()).unwrap_or_default());
                form.network = spec.network;
                form.wireguard_tunnel = spec.wireguard_tunnel;
                form.jump_host = spec.jump_host;
                form.multiplexing = spec.multiplexing;
                form.shell_integration = false;
                form.files_auto_connect = false;
                form.quic = spec.quic;
                let mut options = spec
                    .ssh_options
                    .into_iter()
                    .filter(|(k, _)| {
                        matches!(
                            k.to_ascii_lowercase().as_str(),
                            "hostname"
                                | "port"
                                | "proxyjump"
                                | "proxycommand"
                                | "proxyusefdpass"
                                | "bindaddress"
                                | "bindinterface"
                                | "addressfamily"
                                | "userknownhostsfile"
                                | "globalknownhostsfile"
                                | "hostkeyalgorithms"
                                | "wezterm_ssh_backend"
                        )
                    })
                    .collect::<Vec<_>>();
                options.sort();
                form.options = options
                    .into_iter()
                    .map(|(k, v)| (text_input_with(k), text_input_with(v)))
                    .collect();
                form.advanced_open = !form.options.is_empty();
            }
            Action::Replace => {
                // Leave the stored record alone until an explicit Save.
                spec.password = None;
                spec.identity_file = None;
                self.open_form_for(id, spec);
            }
            Action::Select => return,
        }
        let form = self.form.as_mut().unwrap();
        form.previous_fingerprint = previous;
        form.key_edit = Some(KeyEdit {
            source,
            received,
            confirmed: None,
        });
        self.focus = Focus::Field(if form.entering_fingerprint() {
            FIELD_FINGERPRINT
        } else {
            FIELD_NAME
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_host_key(
        &mut self,
        ctx: &DrawContext,
        section_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        cursor_on: bool,
        x: f32,
        y: f32,
        w: f32,
    ) -> anyhow::Result<f32> {
        let Some(form) = self.form.as_ref() else {
            return Ok(y);
        };
        let adding = form.editing.is_none();
        let editing = form.key_edit.is_some();
        let entry = form.entering_fingerprint();
        let pinned = form
            .original
            .as_ref()
            .is_some_and(|spec| spec.host_key.is_some())
            || form
                .key_edit
                .as_ref()
                .is_some_and(|edit| edit.source.is_pinned());
        let fingerprint = form.fingerprint();
        let confirmed = form
            .key_edit
            .as_ref()
            .and_then(|edit| edit.confirmed.as_ref())
            == Some(&fingerprint);
        let tr = crate::i18n::tr;
        let pad = ctx.px(20.0);
        let left = x + pad;
        let inner = (w - pad * 2.0).max(1.0);
        let gap = ctx.px(12.0);
        let line_h = ctx.metrics.cell_size.height as f32;
        let section_h = section_ctx.metrics.cell_size.height as f32;
        let measure = |text: &str| ctx.measure_text_width(font, text) / inner;
        let mut lines = Vec::new();
        if let Some(previous) = &form.previous_fingerprint {
            lines.push((
                tr(if pinned {
                    "ssh-host-key-saved"
                } else {
                    "ssh-host-key-last"
                }),
                palette.muted_text,
            ));
            let ink = if editing {
                palette.secondary_text
            } else {
                palette.text
            };
            lines.extend(
                fingerprint_lines(previous, measure)
                    .into_iter()
                    .map(|line| (line, ink)),
            );
        } else if pinned {
            lines.extend(
                wrap_snippet_text_for_width(&tr("ssh-host-key-locked"), 8, false, measure)
                    .into_iter()
                    .map(|line| (line, palette.danger)),
            );
        } else if !editing {
            lines.push((tr("ssh-host-key-default"), palette.muted_text));
        }
        if editing {
            let note = tr(if adding {
                "ssh-host-key-add-note"
            } else {
                "ssh-host-key-replace-note"
            });
            lines.extend(
                wrap_snippet_text_for_width(&note, 12, false, measure)
                    .into_iter()
                    .map(|line| (line, palette.secondary_text)),
            );
            if wezterm_ssh::valid_host_fingerprint(&fingerprint) {
                lines.push((tr("ssh-host-key-new"), palette.accent));
                lines.extend(
                    fingerprint_lines(&fingerprint, measure)
                        .into_iter()
                        .map(|line| (line, palette.text)),
                );
            }
        }
        let mut buttons = vec![];
        if editing {
            if !confirmed {
                buttons.push((tr("ssh-host-key-confirm"), SshViewAction::ConfirmKey));
            }
        } else {
            if form.previous_fingerprint.is_some() {
                let copied = form
                    .fingerprint_copied_until
                    .is_some_and(|end| Instant::now() < end);
                buttons.push((
                    tr(if copied {
                        "ssh-host-key-copied"
                    } else {
                        "ssh-host-key-copy"
                    }),
                    SshViewAction::CopyFingerprint,
                ));
            }
            buttons.push((tr("ssh-host-key-add"), SshViewAction::EditKey(Action::Add)));
            buttons.push((
                tr("ssh-host-key-replace"),
                SshViewAction::EditKey(Action::Replace),
            ));
        }
        let button_h = ctx.px(BTN_H);
        let widths: Vec<_> = buttons
            .iter()
            .map(|(label, _)| (ctx.measure_text_width(font, label) + ctx.px(48.0)).min(inner))
            .collect();
        let (spots, buttons_h) = flow_row(&widths, inner, gap, button_h);
        let mut rows = vec![line_h * lines.len() as f32];
        if entry {
            rows.push(Self::field_row_height(ctx));
        }
        rows.push(if confirmed { line_h } else { buttons_h });
        let title = tr(if !editing {
            "ssh-host-key-title"
        } else if adding {
            "ssh-host-key-add"
        } else {
            "ssh-host-key-replace"
        });
        let height = Self::inspector_card_height(ctx, section_h, &rows);
        let mut fy = Self::paint_inspector_card(
            ctx,
            section_ctx,
            layers,
            section_font,
            palette,
            tokens,
            title.trim_end_matches('…'),
            rect(x, y, w, height),
        )?;
        for (text, ink) in lines {
            ctx.draw_text(layers, font, left, fy, &text, ink, inner)?;
            fy += line_h;
        }
        fy += ctx.px(FIELD_GAP);
        if entry {
            let value = self.form.as_ref().unwrap().fields[FIELD_FINGERPRINT]
                .text()
                .to_string();
            fy = self.paint_field_hinted(
                ctx,
                layers,
                font,
                palette,
                tokens,
                cursor_on,
                &tr("ssh-host-key-new"),
                FIELD_FINGERPRINT,
                &value,
                "SHA256:…",
                left,
                fy,
                inner,
            )? + ctx.px(FIELD_GAP);
        }
        if confirmed {
            ctx.draw_text(
                layers,
                font,
                left,
                fy,
                &format!("✓ {}", tr("ssh-host-key-confirm")),
                palette.accent,
                inner,
            )?;
        } else {
            for (((label, action), width), (dx, dy)) in buttons.iter().zip(widths).zip(spots) {
                let state = self.button_state(*action);
                draw_button(
                    ctx,
                    layers,
                    font,
                    &mut self.widgets,
                    palette,
                    ButtonSpec {
                        label,
                        action: *action,
                        rect: rect(left + dx, fy + dy, width, button_h),
                        state,
                        kind: WidgetKind::Button,
                        variant: ButtonVariant::Glass,
                    },
                )?;
            }
        }
        Ok(y + height + ctx.px(INSPECTOR_CARD_GAP))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh_host_keys::Action;

    fn sample() -> SshHostSpec {
        serde_json::from_value(serde_json::json!({
            "label":"Linux", "host":"192.0.2.10", "username":"example", "port":2222,
            "ssh_options":{"ForwardAgent":"yes", "RemoteCommand":"example", "BindAddress":"192.0.2.2"},
            "identity_file":"example", "password":"example",
            "files_auto_connect":true, "shell_integration":true
        })).unwrap()
    }

    fn fingerprint(c: char) -> String {
        format!("SHA256:{}A", c.to_string().repeat(42))
    }

    #[test]
    fn key_review_keeps_pending_host_edits_and_incomplete_options() {
        let mut view = SshHostsView::new();
        let mut host = sample();
        host.password = None;
        view.open_form_for("example", host);
        assert!(view.can_review_key());
        view.form.as_mut().unwrap().fields[FIELD_NAME] = text_input_with("Work".into());
        view.apply(SshViewAction::EditKey(Action::Replace));
        assert_eq!(
            view.form.as_ref().unwrap().fields[FIELD_NAME].text(),
            "Work"
        );
        assert!(view.form.as_ref().unwrap().key_edit.is_none());
        let form = view.form.as_mut().unwrap();
        form.fields[FIELD_NAME] = text_input_with("Linux".into());
        form.options
            .push((TextInputState::new(), text_input_with("pending".into())));
        assert!(!view.can_review_key());
    }

    #[test]
    fn adding_a_system_preserves_only_the_route() {
        let mut view = SshHostsView::new();
        view.begin_key_edit(Action::Add, "example", sample(), None);
        let form = view.form.as_mut().unwrap();
        assert_eq!(form.fields[FIELD_HOST].text(), "192.0.2.10");
        assert_eq!(form.fields[FIELD_PORT].text(), "2222");
        assert!(form.original.is_none() && form.editing.is_none());
        for index in [FIELD_NAME, FIELD_USER, FIELD_IDENTITY, FIELD_PASSWORD] {
            assert!(form.fields[index].text().is_empty());
        }
        assert!(!form.files_auto_connect && !form.shell_integration);
        assert_eq!(form.options.len(), 1);
        assert_eq!(form.options[0].0.text(), "BindAddress");
        assert_eq!(tab_stops_for(form)[0], Focus::Field(FIELD_FINGERPRINT));
        assert!(form.checked_key().is_err());
        form.fields[FIELD_FINGERPRINT] = text_input_with(fingerprint('A'));
        form.confirm_key();
        assert!(
            form.checked_key().is_err(),
            "a system needs a distinct name"
        );
        form.fields[FIELD_NAME] = text_input_with("Windows".into());
        form.fields[FIELD_FINGERPRINT] = text_input_with(fingerprint('B'));
        assert!(
            form.checked_key().is_err(),
            "approval cannot carry over to another key"
        );
        view.apply(SshViewAction::Cancel);
        assert!(view.form.is_none());
    }

    #[test]
    fn received_key_is_read_only_and_an_unverified_replace_does_nothing() {
        let mut view = SshHostsView::new();
        let original = sample();
        view.begin_key_edit(
            Action::Replace,
            "example",
            original.clone(),
            Some(fingerprint('A')),
        );
        let form = view.form.as_ref().unwrap();
        assert!(!tab_stops_for(form).contains(&Focus::Field(FIELD_FINGERPRINT)));
        assert!(form.fields[FIELD_PASSWORD].text().is_empty());
        assert!(form.fields[FIELD_IDENTITY].text().is_empty());
        assert!(form.checked_key().is_err());
        assert!(view.persist_form().is_none());
        assert!(view.form.is_some());
        view.apply(SshViewAction::Cancel);
        assert!(view.form.is_none());
        assert_eq!(original, sample());
    }

    // Exercise the real catalog and encrypted storage in a fresh process:
    // neither the mux singleton nor HOME may be replaced under other tests.
    #[cfg(unix)]
    #[test]
    fn two_systems_keep_their_own_records_credentials_and_trust() {
        const CHILD: &str = "THINKTERM_TEST_SYSTEM_HOME";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = tempfile::tempdir().unwrap();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "two_systems_keep_their_own_records_credentials_and_trust",
                    "--test-threads=1",
                ])
                .env(CHILD, home.path())
                .env("HOME", home.path())
                .env("XDG_DATA_HOME", home.path())
                .env("XDG_CONFIG_HOME", home.path())
                .env("XDG_RUNTIME_DIR", home.path())
                .env_remove("SSH_AUTH_SOCK")
                .output()
                .unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
            return;
        };
        let path = ssh_hosts::ssh_hosts_store_path().unwrap();
        assert!(path.starts_with(&home) && !path.exists());
        let mux = std::sync::Arc::new(mux::Mux::new(None));
        mux::Mux::set_mux(&mux);
        crate::ssh_host_keys::install();
        let mut original = sample();
        original.password = Some(crate::secret::encrypt("example").unwrap());
        let id = ssh_hosts::try_create_host(original.clone()).unwrap();
        let mut view = SshHostsView::new();
        let second = fingerprint('B');
        view.begin_key_edit(Action::Add, &id, original.clone(), Some(second.clone()));
        let form = view.form.as_mut().unwrap();
        form.fields[FIELD_NAME] = text_input_with("Windows".to_string());
        form.fields[FIELD_USER] = text_input_with("example".to_string());
        form.fields[FIELD_PASSWORD] = text_input_with("different".to_string());
        form.confirm_key();
        let second_id = view.persist_form().expect("save the new system");
        assert_ne!(id, second_id);
        let saved = ssh_hosts::host_spec(&second_id).unwrap();
        assert_eq!(ssh_hosts::host_spec(&id).unwrap(), original);
        assert_eq!(ssh_hosts::endpoint(&original), ssh_hosts::endpoint(&saved));
        assert_ne!(
            ssh_hosts::ssh_domain_name(&original),
            ssh_hosts::ssh_domain_name(&saved)
        );
        assert_ne!(
            ssh_hosts::connect_domain_name(&original),
            ssh_hosts::connect_domain_name(&saved)
        );
        assert_ne!(
            ssh_hosts::host_project_path(&original),
            ssh_hosts::host_project_path(&saved)
        );
        let disk = std::fs::read_to_string(&path).unwrap();
        assert!(!disk.contains(&second) && !disk.contains("different"));
        let loaded = thinkterm_core::ssh_hosts::list_saved_hosts_from_path(&path).unwrap();
        assert_eq!(loaded.len(), 2);
        let restored = &loaded.iter().find(|e| e.id == second_id).unwrap().spec;
        assert!(restored.host_key.as_ref().unwrap().fingerprint().as_ref() == Some(&second));
        let (first_config, _) = ssh_hosts::files_connection(&id)
            .unwrap()
            .resolve_attempt()
            .unwrap();
        assert_eq!(
            first_config.get(wezterm_ssh::OTHER_SYSTEMS),
            Some(&wezterm_ssh::host_key_tag(&second))
        );
        assert!(!first_config.contains_key(wezterm_ssh::HOST_PIN));
        let (old_config, secrets) = ssh_hosts::files_connection(&second_id)
            .unwrap()
            .resolve_attempt()
            .unwrap();
        assert!(secrets.host.as_deref() == Some("different"));
        assert!(wezterm_ssh::host_identity_current(&old_config));
        let legacy = wezterm_ssh::HostKeyReview {
            id: id.clone(),
            route: Some(thinkterm_core::ssh_hosts::saved_host_route(&original)),
            expected: None,
        };
        assert!(!crate::ssh_host_keys::allows(&legacy, Some(&second)));
        assert!(crate::ssh_host_keys::allows(
            &legacy,
            Some(&fingerprint('A'))
        ));
        let mut stale = old_config.clone();
        stale.insert(
            wezterm_ssh::SAVED_HOST_ROUTE.to_string(),
            "another-route".into(),
        );
        assert!(!wezterm_ssh::host_identity_current(&stale));
        stale = old_config.clone();
        stale.remove(wezterm_ssh::HOST_PIN);
        assert!(!wezterm_ssh::host_identity_current(&stale));
        let mut duplicate = saved.clone();
        duplicate.host_key.as_mut().unwrap().system = Some(42);
        duplicate.label = "another".into();
        assert!(ssh_hosts::try_create_host(duplicate).is_err());
        assert!(ssh_hosts::build_mosh_fallback_spawn(&saved).is_err());
        let third = fingerprint('C');
        view.begin_key_edit(
            Action::Replace,
            &second_id,
            saved.clone(),
            Some(third.clone()),
        );
        view.form.as_mut().unwrap().confirm_key();
        assert_eq!(view.persist_form().as_deref(), Some(second_id.as_str()));
        let changed = ssh_hosts::host_spec(&second_id).unwrap();
        assert!(changed.password.is_none());
        assert!(changed.host_key.as_ref().unwrap().fingerprint().as_ref() == Some(&third));
        assert!(!wezterm_ssh::host_identity_current(&old_config));
        let (new_config, _) = ssh_hosts::files_connection(&second_id)
            .unwrap()
            .resolve_attempt()
            .unwrap();
        assert!(secrets.for_attempt(&new_config).host.is_none());
        assert!(
            ssh_hosts::try_update_host(&second_id, saved).is_err(),
            "a stale window cannot restore the first key"
        );
        let mut stale_view = SshHostsView::new();
        stale_view.begin_key_edit(Action::Replace, &second_id, changed.clone(), Some(second));
        stale_view.form.as_mut().unwrap().confirm_key();
        let mut moved = changed.clone();
        moved.host = "192.0.2.11".into();
        assert_eq!(
            ssh_hosts::try_update_host(&second_id, moved.clone())
                .unwrap()
                .as_ref(),
            Some(&second_id)
        );
        assert!(!wezterm_ssh::host_identity_current(&new_config));
        assert!(stale_view.persist_form().is_none());
        assert_eq!(ssh_hosts::host_spec(&second_id).unwrap(), moved);
        let (moved_config, _) = ssh_hosts::files_connection(&second_id)
            .unwrap()
            .resolve_attempt()
            .unwrap();
        assert!(wezterm_ssh::host_identity_current(&moved_config));
        assert!(ssh_hosts::try_remove_host(&second_id).unwrap());
        assert!(!wezterm_ssh::host_identity_current(&moved_config));
        assert!(!wezterm_ssh::host_identity_current(&new_config));
        assert_eq!(ssh_hosts::host_spec(&id).unwrap(), original);
        mux::Mux::shutdown();
    }
}
