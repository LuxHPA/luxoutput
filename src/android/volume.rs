// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The hardware volume of a USB DAC, which the player sets and the DAC can
//! change on its own, with its keys.
//!
//! A USB DAC that changes its volume or mute on its own moves the player
//! along: the library reports the level of the DAC as followed, and keeps it,
//! without writing it back, until the player asks for a level that is not
//! the echo of that report.

use std::sync::Mutex;

use luxoutput_uac::VolumeChange;

use crate::android::lock;
use crate::format::{FixedGain, Followed, HardwareLevel};

/// The lowest level a gain of the player tells apart from mute: one unit of
/// its 16.16 fixed point.
pub(crate) const GAIN_FLOOR_DB: f64 = -96.0;

/// The 16.16 fixed point gain of `db`, rounded down: at most `db`.
fn raw_gain(db: f64) -> i32 {
    (10f64.powf(db / 20.0) * 65536.0).floor() as i32
}

/// The volume and mute read from a USB DAC, of the controls it has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DacRead {
    pub(crate) db: Option<f64>,
    pub(crate) muted: Option<bool>,
}

/// The level a USB DAC set on its own, which the player keeps.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DacLevel {
    db: Option<f64>,
    muted: bool,
}

/// The volume of the USB DAC the player plays on.
struct Live {
    /// The level in dB the player last asked for.
    level: Option<f64>,
    /// The level the DAC set on its own since, with what was reported of it:
    /// nothing when the DAC has no range.
    dac: Option<(DacLevel, Option<Followed>)>,
    /// What the library last read of the DAC.
    known: Option<DacRead>,
}

static LIVE: Mutex<Live> = Mutex::new(Live {
    level: None,
    dac: None,
    known: None,
});
/// Keeps a change a USB DAC makes on its own from landing between the read
/// of the level the player follows and the volume it applies.
static APPLYING: Mutex<()> = Mutex::new(());

/// The level of the player: in dB, the one the USB DAC set on its own or
/// else the one the player asked for, and whether the DAC muted itself.
pub(crate) fn current() -> (Option<f64>, bool) {
    let live = lock(&LIVE);
    match live.dac {
        Some((dac, _)) => (dac.db.or(live.level), dac.muted),
        None => (live.level, false),
    }
}

/// Applies the volume `db` the player asks for with the gains `left` and
/// `right`. While the gains are those reported for the level the USB DAC set
/// on its own, `apply` gets that level, in dB and mute, and leaves the DAC as
/// it is; otherwise the player moved, and `apply` gets nothing and sets `db`.
/// No change of the DAC is followed until `apply` returns.
pub(crate) fn apply_followed<R>(
    db: f64,
    gains: (FixedGain, FixedGain),
    apply: impl FnOnce(Option<(Option<f64>, bool)>) -> R,
) -> R {
    let _applying = lock(&APPLYING);
    let followed = {
        let mut live = lock(&LIVE);
        match live.dac {
            Some((dac, Some(followed))) if (followed.left, followed.right) == gains => {
                Some((dac.db.or(live.level), dac.muted))
            }
            _ => {
                live.dac = None;
                live.level = Some(db);
                None
            }
        }
    };
    apply(followed)
}

/// What the library last read of the USB DAC the player plays on; nothing
/// before its first open.
pub(crate) fn known() -> Option<DacRead> {
    lock(&LIVE).known
}

/// The library read the volume and mute of the USB DAC the player plays on.
pub(crate) fn read(read: DacRead) {
    lock(&LIVE).known = Some(read);
}

/// The level `db` and mute as the player reports it: gains never above the
/// level, at most unity, and `range`, the range in dB of the USB DAC, from
/// at least [`GAIN_FLOOR_DB`] to at most 0 dB.
pub(crate) fn followed(db: f64, muted: bool, range: (f64, f64)) -> Followed {
    let gain = FixedGain::from_raw(raw_gain(db.min(0.0)));
    let top = range.1.clamp(GAIN_FLOOR_DB, 0.0);
    let centi = |db: f64| (db * 100.0).round() as i32;
    Followed {
        left: gain,
        right: gain,
        level: HardwareLevel::decibels(db, db, muted),
        minimum_centi_db: centi(range.0.clamp(GAIN_FLOOR_DB, top)),
        maximum_centi_db: centi(top),
    }
}

/// A USB DAC with the range in dB `range` changed its volume or mute on its
/// own: the player keeps the level of the DAC. Returns what the player
/// follows, when it has a level and the DAC a range.
pub(crate) fn follow(change: &VolumeChange, range: Option<(f64, f64)>) -> Option<Followed> {
    let applying = lock(&APPLYING);
    let followed = {
        let mut live = lock(&LIVE);
        live.known = Some(DacRead {
            db: change.db,
            muted: change.muted,
        });
        let dac = DacLevel {
            db: change.db,
            muted: change.muted.unwrap_or(false),
        };
        let db = dac
            .db
            .or(live.dac.and_then(|(dac, _)| dac.db))
            .or(live.level);
        db.map(|db| {
            let followed = range.map(|range| followed(db, dac.muted, range));
            live.dac = Some((dac, followed));
            followed
        })
    };
    drop(applying);
    let changed = match (change.volume_changed, change.mute_changed) {
        (true, true) => "volume and mute",
        (true, false) => "volume",
        _ => "mute",
    };
    log::info!(
        "the DAC changed its {changed}: unit {}, volume {}, mute {}: {}",
        change.unit,
        change
            .db
            .map_or("none".to_owned(), |db| format!("{db:.2} dB")),
        change
            .muted
            .map_or("none".to_owned(), |muted| muted.to_string()),
        match followed {
            Some(Some(followed)) =>
                format!("the player follows at {:.2} dB", followed.left.decibels()),
            Some(None) => "the DAC reports no range, so the player gets no volume event".to_owned(),
            None => "the player has no level to follow it with".to_owned(),
        }
    );
    followed.flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A USB DAC reports its range, from -96 dB to 0 dB at most.
    #[test]
    fn the_range_is_the_one_of_the_dac() {
        let range = |range| {
            let followed = followed(-20.0, false, range);
            (followed.minimum_centi_db, followed.maximum_centi_db)
        };
        assert_eq!(range((-80.5, 0.0)), (-8_050, 0));
        assert_eq!(range((-97.0, 0.0)), (-9_600, 0));
        assert_eq!(range((-60.0, 6.0)), (-6_000, 0));
    }
}
