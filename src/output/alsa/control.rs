// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The -V control, held open from the open of the PCM that names its card to the open that
//! names another one: the service thread follows its changes while playing and while stopped.
use super::device::Mixer;
use crate::{
    format::{FixedGain, Followed, VolumeWrite},
    stream,
};
use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex},
};

/// The -V control of the process, shared by every output and the service thread.
pub(crate) static CONTROL: LazyLock<VolumeControl> = LazyLock::new(VolumeControl::default);

/// The -V control and what the player knows of its level.
#[derive(Default)]
pub(crate) struct VolumeControl(Mutex<State>);
#[derive(Default)]
struct State {
    mixer: Option<Mixer>,
    /// The latest change followed, until the player writes the control.
    current: Option<Followed>,
    /// The gains adopted for the changes followed.
    adopted: Pending,
    /// The gains the control holds for the player: the latest written or
    /// adopted. A control opened again, as a DAC plugged back in, takes them
    /// before it plays.
    wanted: Option<(FixedGain, FixedGain)>,
}

impl State {
    /// Takes `followed` as the level the control holds for the player.
    fn adopt(&mut self, followed: Followed) {
        let adopted = (followed.left, followed.right);
        self.adopted.push(adopted);
        self.current = Some(followed);
        self.wanted = Some(adopted);
    }
}
impl VolumeControl {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Opens `mixer` on `device` in place of the control of the previous open,
    /// unless it is that control and its events are read. A control opened
    /// again holds a level of its own: the changes followed on the previous one
    /// no longer stand for it, and it takes the gains wanted.
    /// The service thread follows the control from its first open.
    pub(super) fn attach(&'static self, device: &str, mixer: &stream::Mixer) {
        let state = &mut *self.state();
        if state
            .mixer
            .as_ref()
            .is_some_and(|open| open.follows(device, mixer))
        {
            return;
        }
        state.mixer = Mixer::open(device, &mixer.name, mixer.index);
        if state.mixer.is_some() {
            crate::events::follow(
                std::ptr::from_ref(self) as usize,
                Box::new(|| self.follow()),
            );
        }
        state.current = None;
        state.adopted.0.clear();
        if let (Some(mixer), Some((left, right))) = (state.mixer.as_mut(), state.wanted) {
            mixer.set_volume(left, right);
        }
    }
    /// Whether the control is open on the card.
    pub(super) fn attached(&self) -> bool {
        self.state().mixer.is_some()
    }
    /// Reads the events of the control and returns a level it took outside the player.
    fn follow(&self) -> Option<Followed> {
        let state = &mut *self.state();
        let followed = state.mixer.as_mut().and_then(Mixer::follow)?;
        state.adopt(followed);
        Some(followed)
    }
    /// What the player adopts for the level the control holds now, when it is open:
    /// the requests that stand for it only read it, as for a change followed.
    pub(crate) fn current(&self) -> Option<Followed> {
        let state = &mut *self.state();
        let followed = state.mixer.as_mut().and_then(Mixer::current)?;
        state.adopt(followed);
        Some(followed)
    }
    /// Applies a requested volume and returns what it left on the control.
    /// A request standing for a change followed, the latest or one whose request
    /// is still on the way, only reads it: writing it back could move the
    /// control by a step, and an older change written after a newer one would
    /// undo it.
    pub(super) fn apply(&self, left: FixedGain, right: FixedGain) -> VolumeWrite {
        let state = &mut *self.state();
        let Some(mixer) = state.mixer.as_mut() else {
            return VolumeWrite {
                level: None,
                refused: true,
            };
        };
        let gains = (left, right);
        if state.adopted.take(gains) || state.current.is_some_and(|c| (c.left, c.right) == gains) {
            VolumeWrite {
                level: mixer.read_volume(),
                refused: false,
            }
        } else {
            state.adopted.0.clear();
            state.current = None;
            state.wanted = Some(gains);
            mixer.set_volume(left, right)
        }
    }
}

/// Gains of the changes followed whose requests have not come back yet; the
/// oldest goes first.
struct Pending(VecDeque<(FixedGain, FixedGain)>);
impl Pending {
    /// Changes kept while their requests are on the way.
    const DEPTH: usize = 8;
    fn push(&mut self, gains: (FixedGain, FixedGain)) {
        if self.0.len() == Self::DEPTH {
            self.0.pop_front();
        }
        self.0.push_back(gains);
    }
    /// Whether `gains` are kept. The latest such change goes, with every older one:
    /// the requests come back in order, and only the latest of those waiting is sent.
    fn take(&mut self, gains: (FixedGain, FixedGain)) -> bool {
        let Some(index) = self.0.iter().rposition(|&g| g == gains) else {
            return false;
        };
        self.0.drain(..=index);
        true
    }
}
impl Default for Pending {
    fn default() -> Self {
        Self(VecDeque::with_capacity(Self::DEPTH))
    }
}

#[cfg(test)]
mod tests {
    use super::{FixedGain, Pending};

    fn gains(raw: i32) -> (FixedGain, FixedGain) {
        (FixedGain::from_raw(raw), FixedGain::from_raw(raw))
    }

    /// Two changes followed before the request of the first comes back: neither
    /// request writes, so the older level never replaces the newer one.
    #[test]
    fn every_adopted_change_is_recognized_until_it_comes_back() {
        let mut adopted = Pending::default();
        adopted.push(gains(30_000));
        adopted.push(gains(20_000));
        assert!(adopted.take(gains(30_000)));
        assert!(!adopted.take(gains(40_000)));
        assert!(adopted.take(gains(20_000)));
        assert!(!adopted.take(gains(20_000)));
        assert!(!adopted.take(gains(30_000)));
    }

    /// The latest change that comes back takes the older ones with it.
    #[test]
    fn the_latest_change_takes_the_older_ones() {
        let mut adopted = Pending::default();
        for raw in [30_000, 20_000, 30_000, 25_000] {
            adopted.push(gains(raw));
        }
        assert!(adopted.take(gains(30_000)));
        assert!(!adopted.take(gains(20_000)));
        assert!(adopted.take(gains(25_000)));
        assert!(!adopted.take(gains(30_000)));
    }

    #[test]
    fn the_oldest_change_goes_beyond_the_depth() {
        let mut adopted = Pending::default();
        for raw in 0..=Pending::DEPTH as i32 {
            adopted.push(gains(raw + 1));
        }
        assert!(!adopted.take(gains(1)));
        assert!(adopted.take(gains(2)));
    }
}
