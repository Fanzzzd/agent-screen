//! Routes a Placement to an owned window, a stray, recovery, or a Window Request.

use super::super::access::handover::hand_over;
use super::super::access::held::{held_window, take_held};
use super::super::access::request::{ByMode, by_mode, request_window, same_lifetime_in};
use super::super::displays::lifetime::{
    ended_during_lifetime, ended_during_lifetime_in, input_display,
};
use super::super::displays::sync_user_made;
use super::super::wire::{self, PlaceConsentParams, PlaceTargetParams};
use super::hosted_panel::{
    can_fallback_after_no_such_window, collect_candidates, collect_own_display_windows,
    normalize_no_such_window, own_movable_on_display, pick_movable_stray,
};
use super::place_lifecycle::{ReopenCheck, place_and_hold_for_lifetime_with};
use super::recovery::{
    Recovery, closed_app, no_app_window, no_such_window, put_away_candidates, recover_onto,
    reopen_for_place,
};
use super::reopen::reopened_token;
use super::strays::{Holders, app_followed, strays};
use super::{frame_window, move_between_own};
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, FrameRequest, Moved, WindowTarget};
use agent_screen_model::access::{self, Authority, Refusal};
use agent_screen_model::held::Held;
use agent_screen_model::placement::NamedApp;
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value};

type Placed = Map<String, Value>;

enum StrayClaim {
    Moved(Box<Moved>),
    Claimed { serial: u64, token: u64 },
}

impl StrayClaim {
    fn finish(&self, c: &mut Core, window: u32) {
        match self {
            Self::Moved(moved) => c.displays.placed(moved),
            Self::Claimed { token, .. } => c.displays.turns.placed(window, *token),
        }
    }
}

pub(in crate::control::agent) async fn place_window_action(
    core: &Entity<Core>,
    p: &super::super::Args<'_>,
    cx: &mut AsyncApp,
) -> Reply {
    let id = input_display(core, p, cx).await?;
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    let PlaceTargetParams { wanted, app, asked } = wire::place_target_params(p)?;
    let mut place = Place {
        core,
        id,
        initial,
        wanted,
        app,
        asked,
        named: None,
        matcher: None,
        own_err: None,
    };
    if let Some(done) = place.own_window(cx).await? {
        return Ok(done);
    }
    place.name_the_app(cx).await;
    if let Some(done) = place.move_from_own_displays(cx).await? {
        return Ok(done);
    }
    let consent = wire::place_consent_params(p)?;
    // A window of an app the agent started is its own to place; skip
    // out-of-process hosted panels that Accessibility cannot move (#694).
    let stray_list = strays(core, id, cx).await;
    let stray = off(cx, {
        let matcher = place.matcher.clone();
        move || pick_movable_stray(wanted, stray_list, matcher.as_ref())
    })
    .await;
    match stray {
        Some(window) => place.place_stray(window, cx).await,
        None => place.ask_for_other(&consent, cx).await,
    }
}

struct Place<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    wanted: Option<i64>,
    app: Option<String>,
    asked: FrameRequest,
    /// The app the agent named, resolved once: by a running app's name or
    /// bundle id, an installed app's name, or an .app path.
    named: Option<(NamedApp, Option<access::AppId>)>,
    matcher: Option<NamedApp>,
    /// Why the display's own window didn't come back, should nothing else.
    own_err: Option<ControlError>,
}

impl Place<'_> {
    fn ensure_same_live(&self, cx: &AsyncApp) -> Result<(), ControlError> {
        let (id, initial) = (self.id, self.initial);
        self.core.read_with(cx, |c, _| {
            if initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                Ok(())
            } else {
                Err(ended_during_lifetime_in(c, id, initial))
            }
        })
    }

    async fn framed(
        &self,
        target: WindowTarget,
        cx: &mut AsyncApp,
    ) -> Result<Placed, ControlError> {
        frame_window(self.core, self.id, self.initial, target, self.asked, cx).await
    }

    async fn framed_into(
        &self,
        mut reply: Placed,
        target: WindowTarget,
        cx: &mut AsyncApp,
    ) -> Reply {
        self.ensure_same_live(cx)?;
        reply.extend(self.framed(target, cx).await?);
        Ok(reply)
    }

    fn check_existing(&self, window: u32, cx: &mut AsyncApp) -> Result<(), ControlError> {
        self.ensure_same_live(cx)?;
        self.core.update(cx, |c, _| {
            let now = c.elapsed_ms();
            crate::control::turn::check_existing(&mut c.displays, self.id, window, now)
        })
    }

    async fn own_window(&mut self, cx: &mut AsyncApp) -> Result<Option<Placed>, ControlError> {
        let (id, Some(wanted)) = (self.id, self.wanted) else {
            return Ok(None);
        };
        if let Ok(w) = u32::try_from(wanted) {
            self.check_existing(w, cx)?;
        }
        let here = off(cx, move || own_movable_on_display(id, wanted)).await;
        if let Some(window) = here {
            self.check_existing(window.target.window_id, cx)?;
            return self.framed(window.target, cx).await.map(Some);
        }
        // The display's own window, out of sight: minimized, its app hidden,
        // or on another Space. It comes back with its record, and nobody is
        // asked (#413).
        let own_away = off(cx, move || {
            let window = u32::try_from(wanted).ok()?;
            (windows::recorded_owner(window) == Some(id) && !cg::on_screen_ids().contains(&window))
                .then(|| windows::find_any(window))
                .flatten()
        })
        .await;
        match own_away {
            Some(window) => self.bring_back_own(window, cx).await,
            None => Ok(None),
        }
    }

    async fn bring_back_own(
        &mut self,
        window: windows::Window,
        cx: &mut AsyncApp,
    ) -> Result<Option<Placed>, ControlError> {
        let (id, initial, wanted) = (self.id, self.initial, self.wanted.unwrap_or_default());
        self.check_existing(window.target.window_id, cx)?;
        let target = window.target;
        let wid = target.window_id;
        // Still this display's, not taken back, and no Takeover: read
        // with the Take Back count, so a Take Back after this wins.
        let checked = self.core.update(cx, |c, _| {
            let flag = initial.and_then(|(_, lt)| c.live_flag(id, lt))?;
            let own = c.displays.get(id).is_some_and(|d| {
                !d.takeover && d.records.contains_key(&wid) && !d.returned.contains(&wid)
            });
            // A Takeover the user starts meanwhile stops it at once.
            let forwarder = c.forwarder(id);
            Some((flag, own, windows::times_returned(wid), forwarder))
        });
        let Some((flag, own, seen, forwarder)) = checked else {
            return Err(ended_during_lifetime(self.core, id, initial, cx));
        };
        if !own {
            return Err(ControlError::failed(format!(
                "window {wanted} ({}) is the user's now: they took it back",
                window.app
            )));
        }
        tracing::info!(
            "display {id}: its window {wanted} ({}) is out of sight; bringing it back",
            window.app
        );
        let recovered = off(cx, move || {
            windows::recover_own_if(target, id, seen, || {
                flag.load(std::sync::atomic::Ordering::Acquire)
                    && windows::recorded_owner(wid) == Some(id)
                    && !forwarder.agent_stopped()
            })
        })
        .await;
        match recovered {
            Ok(_) => {
                self.ensure_same_live(cx)?;
                self.framed(target, cx).await.map(Some)
            }
            // Taken back or Kept meanwhile: it stays with the user.
            Err(e) if windows::is_users(wid) => Err(ControlError::failed(format!(
                "window {wanted} ({}) stays with the user: {e}",
                window.app
            ))),
            // A closed window is in no Space: its app reopens it below.
            Err(e) => {
                tracing::info!("display {id}: window {wanted} didn't come back ({e}); reopening");
                self.own_err = Some(ControlError::failed(format!(
                    "could not bring window {wanted} ({}) back onto the display: {e}",
                    window.app
                )));
                Ok(None)
            }
        }
    }

    async fn name_the_app(&mut self, cx: &mut AsyncApp) {
        self.named = match self.app.clone() {
            Some(text) => Some(
                off(cx, move || {
                    let found = app::identify(&text);
                    let named = NamedApp::new(&text, found.as_ref().map(|f| f.bundle_id.clone()));
                    (named, found)
                })
                .await,
            ),
            None => None,
        };
        self.matcher = self.named.as_ref().map(|(n, _)| n.clone());
    }

    /// A window on another of the session's displays moves over as a
    /// Placement, with no Window Request (ADR 0016).
    async fn move_from_own_displays(
        &self,
        cx: &mut AsyncApp,
    ) -> Result<Option<Placed>, ControlError> {
        let (id, wanted) = (self.id, self.wanted);
        let others: Vec<DisplayId> = self.core.read_with(cx, |c, _| {
            c.displays
                .get(id)
                .and_then(|d| d.session())
                .map(|key| c.displays.of_session(key))
                .unwrap_or_default()
                .into_iter()
                .filter(|&o| o != id)
                .collect()
        });
        if others.is_empty() {
            return Ok(None);
        }
        let found = off(cx, {
            let matcher = self.matcher.clone();
            move || collect_own_display_windows(id, &others, wanted, matcher.as_ref())
        })
        .await;
        // A window_id names one window: move_between_own says why
        // it can't move. By app name, a window the user took back
        // or made, or one on a display they operate, is skipped for
        // the next (ADR 0016).
        let pick = match (wanted, found.first()) {
            (Some(_), first) => first.copied(),
            (None, _) => self.core.update(cx, |c, _| {
                for &(from, _) in &found {
                    sync_user_made(c, from);
                }
                c.displays.first_movable(id, &found)
            }),
        };
        let Some((from, target)) = pick else {
            return Ok(None);
        };
        self.ensure_same_live(cx)?;
        move_between_own(self.core, from, id, self.initial, target, self.asked, cx)
            .await
            .map(Some)
    }

    /// The windows of the app that the user may hand over, front to back,
    /// with their apps' bundle ids, which Window Access goes by. A window
    /// stuck on a spare is the user's, and so is one waiting on the Transit
    /// Display (ADR 0031) and one on an Agent Display no session holds, such
    /// as one the user made with Peek's + (ADR 0017).
    async fn candidates(&self, cx: &mut AsyncApp) -> Vec<(windows::Window, Option<String>)> {
        let (id, wanted) = (self.id, self.wanted);
        let (spares, unheld) = self.core.read_with(cx, |c, _| {
            let mut ids = c.spare_ids();
            ids.extend(c.displays.transit.display);
            let unheld = c.displays.unheld_ids();
            ids.extend(unheld.iter().copied());
            (ids, unheld)
        });
        off(cx, {
            let matcher = self.matcher.clone();
            move || collect_candidates(id, wanted, matcher.as_ref(), &spares, &unheld)
        })
        .await
    }

    /// Windows the user put away: minimized, their app hidden, or on another
    /// Space. They come onto the display with no Window Request, since the
    /// user can't see them where they are (#221, #413).
    async fn put_away(
        &self,
        cx: &mut AsyncApp,
    ) -> Result<Vec<(windows::Window, Option<String>)>, ControlError> {
        let (wanted, matcher) = (self.wanted, self.matcher.clone());
        let away = off(cx, move || put_away_candidates(wanted, matcher.as_ref())).await;
        away.map_err(|refusal| {
            let name = self.app.clone().unwrap_or_else(|| "the".into());
            ControlError::not_found(format!(
                "could not bring the {name} window onto the display: {}",
                refusal.reason()
            ))
        })
    }

    async fn ask_for_other(&mut self, consent: &PlaceConsentParams, cx: &mut AsyncApp) -> Reply {
        // Any other window is the user's until they hand it over.
        let candidates = self.candidates(cx).await;
        let mut fallback_err = None;
        let has_words = consent.words.is_some();
        if !candidates.is_empty() {
            self.ensure_same_live(cx)?;
            match self.hand_over_one(candidates, consent, cx).await {
                Ok(reply) => return Ok(reply),
                Err(err) if can_fallback_after_no_such_window(&err, has_words, self.wanted) => {
                    fallback_err = Some(normalize_no_such_window(err));
                }
                Err(err) => return Err(normalize_no_such_window(err)),
            }
        }
        // Another session's window, or one on a Review Display:
        // only the user gives it (ADR 0017).
        if let Some((theirs, held)) =
            held_window(self.core, self.id, self.wanted, self.matcher.clone(), cx).await
        {
            self.ensure_same_live(cx)?;
            return take_held(
                self.core,
                self.id,
                self.initial,
                theirs,
                held,
                consent.words.clone(),
                consent.timeout,
                consent.intent.clone(),
                self.asked,
                cx,
            )
            .await
            .map_err(normalize_no_such_window);
        }
        let mut candidates = self.put_away(cx).await?;
        let recovering = !candidates.is_empty();
        let mut recover_err = self.own_err.take().or(fallback_err);
        if recovering && consent.words.is_none() {
            self.ensure_same_live(cx)?;
            match recover_onto(self.core, self.id, self.initial, &candidates, cx).await? {
                Recovery::Placed(reply, target) => {
                    return self.framed_into(reply, target, cx).await;
                }
                // The rest go through the consent flow below.
                Recovery::NeedsConsent(keep, err) => {
                    recover_err = err.map(normalize_no_such_window).or(recover_err);
                    candidates = keep.into_iter().map(|i| candidates[i].clone()).collect();
                }
                Recovery::Failed(err) => {
                    recover_err = err.map(normalize_no_such_window).or(recover_err);
                    candidates.clear();
                }
            }
        }
        if candidates.is_empty() {
            return self.nothing_to_place(recover_err, cx).await;
        }
        self.ensure_same_live(cx)?;
        self.hand_over_one(candidates, consent, cx)
            .await
            .map_err(normalize_no_such_window)
    }

    /// A running app with no window on screen: its window is closed, or its
    /// put-away ones didn't come. It reopens onto the display, as a click on
    /// its Dock icon would show it (#413). Else the agent hears why not.
    async fn nothing_to_place(
        &self,
        recover_err: Option<ControlError>,
        cx: &mut AsyncApp,
    ) -> Reply {
        let (id, wanted) = (self.id, self.wanted);
        let reopen = off(cx, {
            let named = self.named.clone();
            move || closed_app(wanted, named.as_ref())
        })
        .await;
        if let Some((pid, bundle, name)) = reopen {
            self.ensure_same_live(cx)?;
            return reopen_for_place(
                self.core,
                id,
                self.initial,
                pid,
                bundle,
                name,
                wanted,
                self.asked,
                recover_err,
                cx,
            )
            .await;
        }
        if let Some(err) = recover_err {
            return Err(err);
        }
        let text = self.app.clone().unwrap_or_default();
        let holders = self.core.read_with(cx, |c, _| Holders::of(c, id));
        let named = self.named.clone();
        let (message, lock_why) = off(cx, move || {
            let message = match (wanted, named) {
                (Some(window), _) => no_such_window(window, &holders),
                (None, Some((named, found))) => no_app_window(id, &text, &named, found, &holders),
                (None, None) => unreachable!("window_id or app is required"),
            };
            (message, ax::lock_shield_error_message())
        })
        .await;
        tracing::info!("display {id}: place_window offered nothing: {message}");
        if let Some(why) = lock_why {
            return Err(ControlError::failed(format!("{message}: {why}")));
        }
        Err(ControlError::not_found(message))
    }

    async fn hand_over_one(
        &self,
        mut candidates: Vec<(windows::Window, Option<String>)>,
        consent: &PlaceConsentParams,
        cx: &mut AsyncApp,
    ) -> Reply {
        let (core, id, initial) = (self.core, self.id, self.initial);
        let mut last_no_window = None;
        while !candidates.is_empty() {
            // The user's word names its window: the front one.
            let granted = if consent.words.is_some() {
                None
            } else {
                let keys: Vec<(WindowTarget, Option<String>)> = candidates
                    .iter()
                    .map(|(w, b)| (w.target, b.clone()))
                    .collect();
                core.read_with(cx, |c, _| {
                    c.displays.grantable(
                        id,
                        &keys,
                        crate::autonomy::window_subject,
                        crate::autonomy::unrestricted(),
                    )
                })
            };
            let mut pick = granted.unwrap_or(0);
            let mut ask = Asking::default();
            if consent.words.is_none() && granted.is_none() && crate::autonomy::mode().acts() {
                match by_mode(
                    core,
                    id,
                    initial,
                    &candidates,
                    consent.timeout,
                    consent.intent.clone(),
                    cx,
                )
                .await
                .map_err(normalize_no_such_window)?
                {
                    ByMode::Took(reply, target) => {
                        return self.framed_into(reply, target, cx).await;
                    }
                    ByMode::NoWindow { index, error } => {
                        if !can_fallback_after_no_such_window(
                            &error,
                            consent.words.is_some(),
                            self.wanted,
                        ) {
                            return Err(error);
                        }
                        let dropped = candidates.remove(index).0;
                        tracing::info!(
                            "display {id}: skipping window {} ({}) after Accessibility no_such_window",
                            dropped.target.window_id,
                            dropped.app
                        );
                        last_no_window = Some(error);
                        continue;
                    }
                    ByMode::Ask {
                        index,
                        why,
                        held,
                        seq,
                    } => {
                        pick = index;
                        ask = Asking {
                            note: why,
                            held,
                            seq,
                        };
                    }
                }
            }
            self.ensure_same_live(cx)?;
            let (theirs, bundle_id) = candidates.remove(pick);
            let target = theirs.target;
            let app_name = theirs.app.clone();
            match self.handed_over(theirs, bundle_id, ask, consent, cx).await {
                Ok(Handed::Window(reply)) => return self.framed_into(reply, target, cx).await,
                Ok(Handed::Final(reply)) => return Ok(reply),
                Err(err)
                    if can_fallback_after_no_such_window(
                        &err,
                        consent.words.is_some(),
                        self.wanted,
                    ) =>
                {
                    tracing::info!(
                        "display {id}: skipping window {} ({app_name}) after Accessibility no_such_window",
                        target.window_id
                    );
                    last_no_window = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_no_window.expect("non-empty candidates ended only on no_such_window"))
    }

    async fn handed_over(
        &self,
        theirs: windows::Window,
        bundle_id: Option<String>,
        ask: Asking,
        consent: &PlaceConsentParams,
        cx: &mut AsyncApp,
    ) -> Result<Handed, ControlError> {
        let (core, id, initial) = (self.core, self.id, self.initial);
        let target = theirs.target;
        let Asking { note, held, seq } = ask;
        if let Some(other) = held {
            return request_window(
                core,
                id,
                initial,
                theirs,
                Some(other),
                note,
                seq,
                consent.timeout,
                consent.intent.clone(),
                cx,
            )
            .await
            .map(Handed::Window);
        }
        let authority = match &consent.words {
            Some(_) => Authority::Once,
            None => Authority::Grant { bundle_id },
        };
        let allowed = core.read_with(cx, |c, _| {
            c.displays.may_hand_over(id, target, &authority)?;
            authority.check_grant(
                target.window_id,
                crate::autonomy::window_subject,
                crate::autonomy::unrestricted(),
            )
        });
        match allowed {
            Ok(()) => hand_over(
                core,
                id,
                initial,
                theirs,
                authority,
                consent.words.clone(),
                None,
                cx,
            )
            .await
            .map(Handed::Window),
            // Not covered by the grant: the user answers on a card.
            Err(Refusal::NotGranted | Refusal::Excluded) if consent.words.is_none() => {
                request_window(
                    core,
                    id,
                    initial,
                    theirs,
                    None,
                    note,
                    seq,
                    consent.timeout,
                    consent.intent.clone(),
                    cx,
                )
                .await
                .map(Handed::Window)
            }
            // A stray another session's display records, on the
            // user's screen: the user decides (ADR 0017).
            Err(Refusal::Elsewhere) => {
                let held = core.read_with(cx, |c, _| {
                    c.displays.held_by_at(id, target, None, c.elapsed_ms())
                });
                match held {
                    Some(held) => take_held(
                        core,
                        id,
                        initial,
                        theirs,
                        held,
                        consent.words.clone(),
                        consent.timeout,
                        consent.intent.clone(),
                        self.asked,
                        cx,
                    )
                    .await
                    .map(Handed::Final),
                    None => Err(ControlError::failed(
                        Refusal::Elsewhere.message(&theirs.app),
                    )),
                }
            }
            Err(Refusal::Takeover) => Err(ControlError::takeover(
                Refusal::Takeover.message(&theirs.app),
            )),
            Err(refusal) => Err(ControlError::failed(refusal.message(&theirs.app))),
        }
    }

    async fn place_stray(&self, window: windows::Window, cx: &mut AsyncApp) -> Reply {
        let (core, id, initial) = (self.core, self.id, self.initial);
        self.ensure_same_live(cx)?;
        let target = window.target;
        let before = core.read_with(cx, |c, _| {
            c.displays
                .get(id)
                .and_then(|d| d.records.get(&target.window_id).cloned())
        });
        let claim = self.claim_stray(target, cx)?;
        let (expected_serial, place_reopen) = match &claim {
            StrayClaim::Moved(m) => (
                m.to_serial,
                reopened_token(target)
                    .map(|token| ReopenCheck::TokenFrom {
                        token,
                        from: m.from,
                        allow_from_source: true,
                    })
                    .unwrap_or(ReopenCheck::None),
            ),
            StrayClaim::Claimed { serial, .. } => {
                (*serial, ReopenCheck::IfReopened.resolve_initial(target))
            }
        };
        if let Err(e) = place_and_hold_for_lifetime_with(
            core,
            target,
            id,
            initial,
            None,
            None,
            None,
            Some(expected_serial),
            None,
            place_reopen,
            cx,
        )
        .await
        {
            return Err(self.undo_failed_place(target, claim, before, e, cx).await);
        }
        core.update(cx, |c, _| claim.finish(c, target.window_id));
        app_followed(core, id, target, true, cx).await;
        self.ensure_same_live(cx)?;
        self.framed(target, cx).await
    }

    /// A stray the session's other display recorded goes over with that
    /// record, so a Handover stays one (ADR 0016). Any other is claimed.
    fn claim_stray(
        &self,
        target: WindowTarget,
        cx: &mut AsyncApp,
    ) -> Result<StrayClaim, ControlError> {
        let (core, id, initial) = (self.core, self.id, self.initial);
        let recorded_by = core.read_with(cx, |c, _| {
            c.displays
                .list
                .iter()
                .find(|d| {
                    d.id != id
                        && c.displays.same_session(id, d.id)
                        && d.records.contains_key(&target.window_id)
                })
                .map(|d| d.id)
        });
        if let Some(from) = recorded_by {
            let moved = core.update(cx, |c, cx| {
                if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                    return Err(ended_during_lifetime_in(c, id, initial));
                }
                cx.notify();
                c.window_left(from, target.window_id);
                c.displays
                    .move_between(from, id, target, false)
                    .map_err(ControlError::failed)
            })?;
            return Ok(StrayClaim::Moved(Box::new(moved)));
        }
        core.update(cx, |c, cx| {
            if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                return Err(ended_during_lifetime_in(c, id, initial));
            }
            let (serial, token) = c
                .displays
                .claim_stray(id, target)
                .ok_or_else(|| ended_during_lifetime_in(c, id, initial))?;
            cx.notify();
            Ok(StrayClaim::Claimed { serial, token })
        })
    }

    async fn undo_failed_place(
        &self,
        target: WindowTarget,
        claim: StrayClaim,
        before: Option<crate::model::Record>,
        e: String,
        cx: &mut AsyncApp,
    ) -> ControlError {
        let (core, id, initial) = (self.core, self.id, self.initial);
        let same_lt_now = core.read_with(cx, |c, _| same_lifetime_in(c, id, initial));
        let physically_on_id =
            same_lt_now && off(cx, move || windows::physically_on_display(id, target)).await;
        // Still a stray, so the agent can try again, unless the window is
        // physically sitting on `id` (e.g. AXPosition landed before AXSize
        // cancelled and returning it failed) or a newer Hand Over replaced the
        // record (#413).
        let ended_err = core.update(cx, |c, cx| {
            let same_lt = same_lifetime_in(c, id, initial);
            let same_live = initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt));
            claim.finish(c, target.window_id);
            if same_lt && !physically_on_id {
                match claim {
                    StrayClaim::Moved(moved) => c.displays.undo_move(*moved),
                    StrayClaim::Claimed { serial, .. } => {
                        c.displays
                            .restore_record_on_if(id, target.window_id, Some(serial), before);
                    }
                }
                cx.notify();
            }
            (!same_live).then(|| ended_during_lifetime_in(c, id, initial))
        });
        app_followed(core, id, target, physically_on_id, cx).await;
        ended_err.unwrap_or_else(|| ControlError::failed(format!("could not move the window: {e}")))
    }
}

enum Handed {
    /// Still to be given its frame.
    Window(Placed),
    /// Settled by the one that took it.
    Final(Placed),
}

#[derive(Default)]
struct Asking {
    note: Option<crate::autonomy::CardNote>,
    held: Option<Held>,
    seq: Option<u64>,
}
