//! Bug report and App Notes parameter decoders.

use super::Args;
use crate::control::server::ControlError;
use agent_screen_model::report::{self, Filing, Via};

pub(in crate::control) fn report_context_session_key(p: &Args<'_>) -> String {
    p.string("sessionKey").unwrap_or_default()
}

pub(in crate::control) fn file_report_params(p: &Args<'_>) -> Result<(Filing, Via), ControlError> {
    let prefix = format!(
        "https://github.com/{}/issues/new?template={}&",
        report::REPO,
        report::TEMPLATE
    );
    let filing = Filing {
        agent: p.string("agent").unwrap_or_else(|| "An agent".into()),
        title: p
            .string("title")
            .ok_or_else(|| ControlError::invalid("title is required"))?,
        fingerprint: p.string("fingerprint").unwrap_or_default(),
        url: p
            .string("url")
            .filter(|u| u.starts_with(&prefix) && u.len() <= report::MAX_URL)
            .ok_or_else(|| ControlError::invalid(format!("url must start with {prefix}")))?,
        body: p
            .string("body")
            .unwrap_or_default()
            .chars()
            .take(20_000)
            .collect(),
    };
    let via = match p.string("via").as_deref() {
        Some("relay") => Via::Relay,
        _ => Via::Form,
    };
    Ok((filing, via))
}
