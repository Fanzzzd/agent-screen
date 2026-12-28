use super::{
    AsyncApp, ControlError, Core, Entity, Owner, PhoneInfo, PhoneSession, UsePhoneParams, off,
    phone, phones_json, with_phones,
};
use agent_screen_model::phone::choose;
use futures::FutureExt;
use std::time::Duration;

/// Look for phones again, so a device that took another's address since the
/// last scan loses that one's approval.
pub(super) async fn rescan(
    core: &Entity<Core>,
    owner: &Owner,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let generation = core.read_with(cx, |c, _| c.catalog.generation);
    // A scan that a later one overtook tells nothing about now.
    for _ in 0..3 {
        let scope = core.read_with(cx, |c, _| c.catalog.scan(true, false));
        let scan = off(cx, move || phone::hub::discover(scope)).await;
        let applied = core.update(cx, |c, cx| {
            if generation != c.catalog.generation || c.closed.contains(&owner.connection) {
                return None;
            }
            let applies = !c.catalog.outdated(&scan);
            c.sync_phones_with_grace(scan, 3, cx);
            Some(applies)
        });
        match applied {
            Some(true) => return Ok(()),
            Some(false) => {}
            None => break,
        }
    }
    Err(ControlError::failed(
        "Phone selection changed. Request access again.",
    ))
}

pub(super) async fn resolve(
    core: &Entity<Core>,
    owner: &Owner,
    params: &UsePhoneParams,
    cx: &mut AsyncApp,
) -> Result<(PhoneInfo, bool), ControlError> {
    rescan(core, owner, cx).await?;
    let selected = core.read_with(cx, |c, _| {
        choose(&c.phones.ordered(), &params.selector, |p| {
            p.held_by(&owner.session_key, owner.connection)
        })
        .map(|p| p.info.clone())
    });
    let message = match selected {
        Ok(info) => return Ok((info, false)),
        Err(message) => message,
    };
    let candidates = core.read_with(cx, |c, _| {
        if !c.phones.ordered().is_empty()
            && matches!(params.selector.trim().to_lowercase().as_str(), "" | "any")
        {
            return Vec::new();
        }
        c.catalog
            .candidates()
            .into_iter()
            .filter(|p| c.catalog.can_select(p))
            .filter(|p| {
                p.route != agent_screen_model::phone::PhoneRoute::IphoneMirroring
                    || c.catalog.linked().is_some()
            })
            .filter(|p| {
                let session = PhoneSession::new((*p).clone());
                choose(&[&session], &params.selector, |_| false).is_ok()
            })
            .cloned()
            .collect::<Vec<_>>()
    });
    let Some(first) = candidates.first() else {
        let phones = phones_json(core, cx);
        let error = if phones.as_array().is_none_or(Vec::is_empty) {
            "No added phone is available. Ask the user to open Add Device in Agent Screen."
                .to_owned()
        } else {
            message
        };
        return Err(with_phones(ControlError::not_found(error), &phones));
    };
    let (req, rx, offered) = core.update(cx, |c, cx| {
        let (req, rx) = c.enqueue_phone_access(
            first.id.clone(),
            first.name.clone(),
            first.platform,
            first.is_physical,
            owner.clone(),
            None,
            false,
            params.reason.clone(),
            cx,
        );
        let asked: Vec<_> = candidates.iter().map(|p| c.catalog.asked(p)).collect();
        c.catalog.lookups.insert(req, asked.clone());
        (req, rx, asked)
    });
    let timeout = cx
        .background_executor()
        .timer(Duration::from_secs_f64(params.timeout_secs));
    let answer = futures::select! {
        answer=rx.fuse()=>answer.ok().flatten(),
        ()=timeout.fuse()=>{core.update(cx,|c,cx|c.cancel_phone_access(req,cx));None}
    };
    if answer.is_some() {
        rescan(core, owner, cx).await?;
    }
    answer
        .and_then(|id| {
            core.read_with(cx, |c, _| {
                let phone = c.phones.get(&id)?;
                if offered
                    .iter()
                    .any(|a| a.info.id == id && !c.catalog.still(a))
                {
                    return None;
                }
                // Another session can take the phone while this card waits.
                // The usual access rules then decide, naming that session.
                Some((phone.info.clone(), !phone.is_live()))
            })
        })
        .ok_or_else(|| {
            ControlError::failed(
                "No phone was added. Ask the user to open Add Device in Agent Screen.",
            )
        })
}
