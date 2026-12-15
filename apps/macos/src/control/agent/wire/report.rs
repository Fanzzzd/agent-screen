//! Bug report and App Notes parameter decoders.

use super::Args;
use crate::control::server::ControlError;
use agent_screen_model::app_notes;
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

fn app_notes_bundle_id(p: &Args<'_>) -> Result<Option<String>, ControlError> {
    p.string("bundleId")
        .map(|id| app_notes::bundle_id(&id).map_err(|e| ControlError::invalid(e.to_string())))
        .transpose()
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct AppNotesSetParams {
    pub(in crate::control) bundle_id: String,
    pub(in crate::control) note: String,
    pub(in crate::control) append: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct AppNotesDeleteParams {
    pub(in crate::control) bundle_id: Option<String>,
    pub(in crate::control) reset_defaults: bool,
}

pub(in crate::control) fn app_notes_get_params(
    p: &Args<'_>,
) -> Result<Option<String>, ControlError> {
    app_notes_bundle_id(p)
}

pub(in crate::control) fn app_notes_set_params(
    p: &Args<'_>,
) -> Result<AppNotesSetParams, ControlError> {
    let bundle_id =
        app_notes_bundle_id(p)?.ok_or_else(|| ControlError::invalid("bundleId is required"))?;
    Ok(AppNotesSetParams {
        bundle_id,
        note: p.string("note").unwrap_or_default(),
        append: p.flag("append"),
    })
}

pub(in crate::control) fn app_notes_delete_params(
    p: &Args<'_>,
) -> Result<AppNotesDeleteParams, ControlError> {
    Ok(AppNotesDeleteParams {
        bundle_id: app_notes_bundle_id(p)?,
        reset_defaults: p.flag("resetDefaults"),
    })
}
