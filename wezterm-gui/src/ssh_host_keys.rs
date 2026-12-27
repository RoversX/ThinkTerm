//! Review a failed handshake on the desktop. The SSH session has already
//! stopped. Choosing a system only opens its editor, never a connection.

use crate::ssh_hosts::{self, SshHostSpec};
use thinkterm_core::ssh_hosts::saved_host_route;
use wezterm_ssh::HostKeyReview;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(crate) enum Action {
    Add,
    Replace,
    Select,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Review {
    pub id: String,
    pub label: String,
    pub address: String,
    pub fingerprint: String,
    pub expected: Option<String>,
    pub route: String,
    /// A suggestion only. The other entry must pass its own verification.
    pub other: Option<(String, String)>,
}

impl std::fmt::Debug for Review {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Review").finish_non_exhaustive()
    }
}

fn current(spec: &SshHostSpec, expected: Option<&str>) -> bool {
    match (&spec.host_key, expected) {
        (None, None) => true,
        (Some(key), Some(pin)) => key.fingerprint().as_deref() == Some(pin),
        _ => false,
    }
}

impl Review {
    pub fn source(&self) -> Option<SshHostSpec> {
        ssh_hosts::saved_host_spec_if_loaded(&self.id).filter(|spec| {
            saved_host_route(spec) == self.route && current(spec, self.expected.as_deref())
        })
    }
}

pub(crate) fn notice(failure: &wezterm_ssh::HostVerificationFailed) -> bool {
    let Some(review) = &failure.review else {
        return false;
    };
    if failure.jump.is_some() || !wezterm_ssh::valid_host_fingerprint(&failure.key) {
        return false;
    }
    let Some(host) = ssh_hosts::saved_host_spec_if_loaded(&review.id) else {
        return false;
    };
    let route = saved_host_route(&host);
    if review.route.as_ref() != Some(&route) || !current(&host, review.expected.as_deref()) {
        return false;
    }
    let other = ssh_hosts::list_hosts().into_iter().find_map(|(id, spec)| {
        if id == review.id || !ssh_hosts::same_server(&host, &spec) {
            return None;
        }
        let fingerprint = match &spec.host_key {
            Some(key) => key.fingerprint(),
            None => crate::ssh_host_logins::last_fingerprint(&id),
        };
        (fingerprint.as_ref() == Some(&failure.key)).then_some((id, spec.label))
    });
    let recognized = other.is_some();
    crate::security_key_prompt::review_host(Review {
        id: review.id.clone(),
        label: host.label,
        address: failure.remote_address.clone(),
        fingerprint: failure.key.clone(),
        expected: review.expected.clone(),
        route,
        other,
    });
    recognized
}

pub(crate) fn allows(review: &HostKeyReview, seen: Option<&str>) -> bool {
    let id = review.id.as_str();
    let expected = review.expected.as_deref();
    let Some(host) = ssh_hosts::saved_host_spec_if_loaded(id) else {
        return false;
    };
    if review.route.as_ref() != Some(&saved_host_route(&host)) || !current(&host, expected) {
        return false;
    }
    // A legacy entry still uses the shared OpenSSH files. A separate
    // system's key must never be accepted for it, even if somebody
    // added that key to the shared file outside the application.
    if let (None, Some(seen)) = (expected, seen) {
        return !ssh_hosts::list_hosts().iter().any(|(other_id, spec)| {
            other_id != id
                && thinkterm_core::ssh_hosts::is_another_system(&host, spec)
                && spec
                    .host_key
                    .as_ref()
                    .and_then(|key| key.fingerprint())
                    .as_deref()
                    == Some(seen)
        });
    }
    true
}

pub(crate) fn install() {
    wezterm_ssh::on_check_host_identity(allows);
    mux::ssh::on_host_key_change(notice);
}

/// Fingerprints have no word boundaries. Never ellipsize a security
/// decision, even in a narrow inspector or with a large UI font.
pub fn fingerprint_lines(value: &str, mut width: impl FnMut(&str) -> f32) -> Vec<String> {
    let mut lines = vec![];
    let mut line = String::new();
    for c in value.chars() {
        line.push(c);
        if line.len() > c.len_utf8() && width(&line) > 1.0 {
            line.pop();
            lines.push(std::mem::take(&mut line));
            line.push(c);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_wrap_without_losing_a_character() {
        let fingerprint = format!("SHA256:{}A", "B".repeat(42));
        for width in [1, 4, 17, 26, 48, 50, 90] {
            let lines = fingerprint_lines(&fingerprint, |s| s.len() as f32 / width as f32);
            assert!(lines.iter().all(|s| !s.is_empty() && s.len() <= width));
            assert!(lines.concat() == fingerprint);
        }
    }
}
