use super::REPO;
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::VecDeque;
use serde_json::{Value, json};

// MARK: Duplicates and fixes

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Open,
    Closed,
}

/// An issue GitHub's search found.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub number: u64,
    pub state: State,
    /// Why a closed issue closed: "completed" when it was fixed, or
    /// "`not_planned`" or "duplicate".
    pub reason: Option<String>,
    pub title: String,
    pub url: String,
}

/// The search for issues with the report's fingerprint.
pub fn search_query(fingerprint: &str) -> String {
    format!("repo:{REPO} is:issue \"{fingerprint}\"")
}

/// Issues from a GitHub search reply; pull requests are left out.
pub fn parse_search(reply: &Value) -> Vec<Found> {
    reply
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("pull_request").is_none())
        .filter_map(|item| {
            Some(Found {
                number: item.get("number")?.as_u64()?,
                state: match item.get("state")?.as_str()? {
                    "open" => State::Open,
                    _ => State::Closed,
                },
                reason: item
                    .get("state_reason")
                    .and_then(Value::as_str)
                    .map(String::from),
                title: item.get("title")?.as_str()?.to_string(),
                url: item.get("html_url")?.as_str()?.to_string(),
            })
        })
        .collect()
}

/// What to do with a report, given its matches and the latest release.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Nothing matches, or an issue closed as fixed on this release or a
    /// newer one, which may be a regression.
    File { regression_of: Option<u64> },
    /// An open issue has the same fingerprint.
    Duplicate { found: Found },
    /// An issue closed as fixed matches and a newer release exists: update
    /// first.
    Fixed { found: Found, latest: String },
}

pub fn judge(version: &str, found: &[Found], latest: Option<&str>) -> Verdict {
    if let Some(open) = found.iter().find(|f| f.state == State::Open) {
        return Verdict::Duplicate {
            found: open.clone(),
        };
    }
    // Only an issue closed as fixed says anything: one closed as not
    // planned or as a duplicate of another doesn't.
    let Some(closed) = found
        .iter()
        .filter(|f| f.reason.as_deref() == Some("completed"))
        .max_by_key(|f| f.number)
    else {
        return Verdict::File {
            regression_of: None,
        };
    };
    match latest {
        Some(latest) if older(version, latest) => Verdict::Fixed {
            found: closed.clone(),
            latest: latest.trim_start_matches('v').to_string(),
        },
        _ => Verdict::File {
            regression_of: Some(closed.number),
        },
    }
}

/// Whether version `a` is older than `b`: dotted numbers, a leading `v`
/// and any suffix after `-` or `+` ignored. Unreadable versions are never
/// older.
pub fn older(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> Option<Vec<u64>> {
        v.trim()
            .trim_start_matches('v')
            .split(['-', '+'])
            .next()?
            .split('.')
            .map(|p| p.parse().ok())
            .collect()
    }
    match (parts(a), parts(b)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

// MARK: The menu bar's reports

/// A report on its way to the menu bar.
#[derive(Debug, Clone, PartialEq)]
pub struct Filing {
    /// Who reports it: the client's name.
    pub agent: String,
    pub title: String,
    pub fingerprint: String,
    /// The prefilled form.
    pub url: String,
    /// The report as it would leave the Mac, for the card to show.
    pub body: String,
}

/// How a report leaves the Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// The prefilled form, which opens only on the user's click.
    Form,
    /// The owner's relay, which files it with no form.
    Relay,
}

/// A report waiting on the card for the user's click.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub id: u64,
    pub filing: Filing,
}

/// A report the user opened on GitHub, or the relay filed.
#[derive(Debug, Clone, PartialEq)]
pub struct Reported {
    pub title: String,
    pub fingerprint: String,
    pub url: String,
    pub at_ms: u64,
}

/// What filing a report did.
#[derive(Debug, Clone, PartialEq)]
pub enum Filed {
    /// The user turned agent bug reports off: nothing was sent.
    Off,
    /// The relay may file it now: the user agreed to that on the card.
    Send,
    /// It waits on the card until the user opens it.
    Waiting(u64),
    /// The same failure was reported in the last day.
    Again(Reported),
    /// Five reports wait, or the relay filed three in the last hour.
    TooMany,
}

const KEEP_REPORTED: usize = 5;
const MAX_PENDING: usize = 5;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
pub(super) const HOUR_MS: u64 = 60 * 60 * 1000;
const PER_HOUR: usize = 3;

/// Whether agents may report, what the user agreed to, the reports waiting
/// on the card and the ones already reported.
#[derive(Debug, Clone, PartialEq)]
pub struct Reports {
    pub automatic: bool,
    /// The user opened a report from the card once. Only then may a later
    /// report read GitHub's public issues before it waits on the card.
    pub consent: bool,
    /// The user opened a report from a card that said later reports go
    /// through the relay without asking. Only then may the relay file one.
    pub relay_consent: bool,
    pending: VecDeque<Pending>,
    reported: Vec<Reported>,
    next: u64,
}

impl Default for Reports {
    fn default() -> Self {
        Self {
            automatic: true,
            consent: false,
            relay_consent: false,
            pending: VecDeque::new(),
            reported: Vec::new(),
            next: 1,
        }
    }
}

impl Reports {
    pub fn pending(&self) -> Option<&Pending> {
        self.pending.front()
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Newest first.
    pub fn reported(&self) -> impl Iterator<Item = &Reported> {
        self.reported.iter().rev()
    }

    /// An agent's report. A form report always waits on the card; a relay
    /// report goes out at once only after the user's relay consent.
    pub fn file(&mut self, filing: Filing, via: Via, now_ms: u64) -> Filed {
        if !self.automatic {
            return Filed::Off;
        }
        if let Some(earlier) = self.reported.iter().rev().find(|r| {
            r.fingerprint == filing.fingerprint && now_ms.saturating_sub(r.at_ms) < DAY_MS
        }) {
            return Filed::Again(earlier.clone());
        }
        // The same failure again replaces the report waiting.
        if let Some(waiting) = self
            .pending
            .iter_mut()
            .find(|p| p.filing.fingerprint == filing.fingerprint)
        {
            waiting.filing = filing;
            return Filed::Waiting(waiting.id);
        }
        if via == Via::Relay && self.relay_consent {
            let recent = self
                .reported
                .iter()
                .filter(|r| now_ms.saturating_sub(r.at_ms) < HOUR_MS)
                .count();
            if recent >= PER_HOUR {
                return Filed::TooMany;
            }
            self.record(filing, now_ms);
            return Filed::Send;
        }
        if self.pending.len() >= MAX_PENDING {
            return Filed::TooMany;
        }
        Filed::Waiting(self.queue(filing))
    }

    /// Put a report on the card, as a script's preview does. Its id.
    pub fn queue(&mut self, filing: Filing) -> u64 {
        let id = self.next;
        self.next += 1;
        self.pending.push_back(Pending { id, filing });
        id
    }

    /// Open on GitHub on the card for report `id`: this report only. The
    /// form to open. `relay_shown`: the card said later reports go through
    /// the relay, so the click agrees to that too.
    pub fn open(&mut self, id: u64, relay_shown: bool, now_ms: u64) -> Option<String> {
        let at = self.pending.iter().position(|p| p.id == id)?;
        let pending = self.pending.remove(at)?;
        self.consent = true;
        self.relay_consent |= relay_shown;
        let url = pending.filing.url.clone();
        self.record(pending.filing, now_ms);
        Some(url)
    }

    /// Not Now: report `id` is dropped unsent.
    pub fn decline(&mut self, id: u64) {
        self.pending.retain(|p| p.id != id);
    }

    /// Off drops what waits; nothing more is sent until it is on again.
    pub fn set_automatic(&mut self, on: bool) {
        self.automatic = on;
        if !on {
            self.pending.clear();
        }
    }

    fn record(&mut self, filing: Filing, at_ms: u64) {
        self.reported.push(Reported {
            title: filing.title,
            fingerprint: filing.fingerprint,
            url: filing.url,
            at_ms,
        });
        if self.reported.len() > KEEP_REPORTED {
            self.reported.remove(0);
        }
    }

    /// What is kept across launches: the setting, the consents and the
    /// reports opened. Waiting reports are not.
    pub fn to_json(&self) -> Value {
        json!({
            "automatic": self.automatic,
            "consent": self.consent,
            "relayConsent": self.relay_consent,
            "reported": self.reported.iter().map(|r| json!({
                "title": r.title, "fingerprint": r.fingerprint, "url": r.url, "atMs": r.at_ms
            })).collect::<Vec<_>>(),
        })
    }

    pub fn from_json(value: &Value) -> Self {
        let mut reports = Self {
            automatic: value
                .get("automatic")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            consent: value
                .get("consent")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            relay_consent: value
                .get("relayConsent")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            ..Self::default()
        };
        for r in value
            .get("reported")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let (Some(title), Some(url)) = (
                r.get("title").and_then(Value::as_str),
                r.get("url").and_then(Value::as_str),
            ) {
                let at = r.get("atMs").and_then(Value::as_u64).unwrap_or(0);
                let fingerprint = r.get("fingerprint").and_then(Value::as_str).unwrap_or("");
                reports.record(
                    Filing {
                        agent: String::new(),
                        title: title.into(),
                        fingerprint: fingerprint.into(),
                        url: url.into(),
                        body: String::new(),
                    },
                    at,
                );
            }
        }
        reports
    }
}
