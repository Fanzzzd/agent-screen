//! The update channel the user picked, and what a switch does to an update
//! that waits.

use super::{
    cancel_staged, check_in_background, clear_skipped_version, feed, pending, quitting, refresh,
    user_driver,
};
use agent_screen_model::update::{Channel, Next, Refresh};
use parking_lot::Mutex;

/// The update channel, read from its file on first use. The control
/// socket's diagnostics read it off the main thread.
pub(super) static CHANNEL: Mutex<Option<Channel>> = Mutex::new(None);

/// The update channel the user picked in Settings, Stable without one.
pub(crate) fn channel() -> Channel {
    let mut cached = CHANNEL.lock();
    *cached.get_or_insert_with(load_channel)
}

/// Settings' Stable or Nightly: kept in the `update-channel` record,
/// and read by Sparkle's next check. Switching checks at once, so the
/// latest nightly downloads without waiting hours. Leaving Nightly cancels
/// a nightly that waits, or that finishes downloading afterwards.
/// False when `channel` was already the one, or the app quits: what waits
/// then installs as the channel before had it.
pub(crate) fn set_channel(channel: Channel) -> bool {
    if quitting() {
        return false;
    }
    {
        let mut cached = CHANNEL.lock();
        if *cached.get_or_insert_with(load_channel) == channel {
            return false;
        }
        *cached = Some(channel);
    }
    save_channel(channel);
    tracing::info!("update: channel is {}, feed {}", channel.as_str(), feed());
    clear_skipped_version();
    refresh(Refresh::changed_channel);
    match channel {
        Channel::Stable => leave_nightly(),
        Channel::Nightly => check_in_background(),
    }
    true
}

pub(super) fn leave_nightly() {
    user_driver::drop_refused_offer();
    let staged = pending();
    let nightly = staged
        .as_deref()
        .is_some_and(agent_screen_model::update::is_nightly_version);
    // A release that waits stays: it is this channel's too.
    if staged.is_some() && !nightly {
        return;
    }
    refresh(Refresh::disarm);
    cancel_staged(Next::CheckSilently);
}

/// The channel in the instance's store (ADR 0035), as Autonomy Mode keeps
/// its setting: the e2e instance never writes the user's. A value this
/// version doesn't know reads as Stable.
fn load_channel() -> Channel {
    crate::state::store().get::<Channel>().unwrap_or_default()
}

fn save_channel(channel: Channel) {
    if !crate::state::store().put(&channel) {
        tracing::warn!("update: couldn't save the channel");
    }
}
