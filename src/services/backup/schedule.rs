//! Backup slot times: `start + k × every` hours within the day, in the
//! site time zone. Pure; the scheduler and the status card both use it.

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;

/// The slot times of one day, ascending: every `every_hours` hours at the
/// start minute, counted from the start hour both ways (a 21:30 start
/// every 12 h also has 09:30). `every_hours` divides 24 (1, 6, 12 or 24).
pub fn slots_for_day(every_hours: u8, start: Time) -> Vec<Time> {
    let every = i8::try_from(every_hours.clamp(1, 24)).unwrap_or(24);
    (0..24)
        .skip(usize::try_from(start.hour() % every).unwrap_or(0))
        .step_by(usize::try_from(every).unwrap_or(24))
        .filter_map(|hour| Time::new(hour, start.minute(), 0, 0).ok())
        .collect()
}

/// The instants of `day`'s slots. A local time that a DST change skips or
/// repeats resolves with jiff's compatible disambiguation (a skipped time
/// moves forward by the gap, a repeated one takes the earlier instant), so
/// a slot falls at most once per wall-clock time.
fn day_slots(day: Date, tz: &TimeZone, every_hours: u8, start: Time) -> Vec<Timestamp> {
    slots_for_day(every_hours, start)
        .into_iter()
        .filter_map(|t| tz.to_timestamp(day.to_datetime(t)).ok())
        .collect()
}

/// The last slot at or before `now`.
pub fn previous_slot(now: Timestamp, tz: &TimeZone, every_hours: u8, start: Time) -> Timestamp {
    // Today's slots, then the day before's: an earlier slot is among them.
    let mut day = tz.to_datetime(now).date();
    for _ in 0..3 {
        let found = day_slots(day, tz, every_hours, start)
            .into_iter()
            .filter(|at| *at <= now)
            .max();
        if let Some(at) = found {
            return at;
        }
        day = match day.yesterday() {
            Ok(before) => before,
            Err(_) => break,
        };
    }
    // Only at the start of jiff's range.
    now
}

/// The first slot strictly after `now`.
pub fn next_slot(now: Timestamp, tz: &TimeZone, every_hours: u8, start: Time) -> Timestamp {
    // Today's slots, then the next day's: a later slot is among them.
    let mut day = tz.to_datetime(now).date();
    for _ in 0..3 {
        let found = day_slots(day, tz, every_hours, start)
            .into_iter()
            .filter(|at| *at > now)
            .min();
        if let Some(at) = found {
            return at;
        }
        day = match day.tomorrow() {
            Ok(next) => next,
            Err(_) => break,
        };
    }
    // Only at the end of jiff's range.
    now
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::time;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn next_slot_same_day_and_next_day() {
        let tz = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        // 10:00 local (UTC+7): the 15:00 slot of a 03:00 / 6 h schedule.
        let now = at("2026-12-12T03:00:00Z");
        assert_eq!(
            next_slot(now, &tz, 6, time(3, 0, 0, 0)),
            at("2026-12-12T08:00:00Z")
        );
        // 22:00 local: the next one is 03:00 tomorrow.
        let late = at("2026-12-12T15:00:00Z");
        assert_eq!(
            next_slot(late, &tz, 6, time(3, 0, 0, 0)),
            at("2026-12-12T20:00:00Z")
        );
        // Daily: one slot a day.
        assert_eq!(
            next_slot(now, &tz, 24, time(3, 0, 0, 0)),
            at("2026-12-12T20:00:00Z")
        );
    }

    #[test]
    fn next_slot_is_strictly_after_now_and_wraps_the_start() {
        let tz = TimeZone::UTC;
        // Exactly on a slot: the following one.
        assert_eq!(
            next_slot(at("2026-12-12T09:00:00Z"), &tz, 6, time(3, 0, 0, 0)),
            at("2026-12-12T15:00:00Z")
        );
        // A 21:30 start every 12 h also runs at 09:30.
        assert_eq!(
            next_slot(at("2026-12-12T00:00:00Z"), &tz, 12, time(21, 30, 0, 0)),
            at("2026-12-12T09:30:00Z")
        );
        // Hourly keeps the start minute.
        assert_eq!(
            next_slot(at("2026-12-12T10:20:00Z"), &tz, 1, time(3, 15, 0, 0)),
            at("2026-12-12T11:15:00Z")
        );
    }

    #[test]
    fn slots_6h_from_0300() {
        let t = |h, m| time(h, m, 0, 0);
        assert_eq!(
            slots_for_day(6, t(3, 0)),
            [t(3, 0), t(9, 0), t(15, 0), t(21, 0)]
        );
        // Hourly: 24 slots at the start minute, from midnight.
        let hourly = slots_for_day(1, t(3, 15));
        assert_eq!(hourly.len(), 24);
        assert_eq!(hourly[0], t(0, 15));
        assert_eq!(hourly[23], t(23, 15));
        assert!(hourly.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(slots_for_day(24, t(3, 0)), [t(3, 0)]);
        assert_eq!(slots_for_day(12, t(21, 30)), [t(9, 30), t(21, 30)]);
    }

    #[test]
    fn next_slot_crosses_midnight_in_tz() {
        let tz = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        // 22:00 local on the 12th: 03:00 local on the 13th.
        let now = at("2026-12-12T15:00:00Z");
        assert_eq!(
            next_slot(now, &tz, 6, time(3, 0, 0, 0)),
            at("2026-12-12T20:00:00Z")
        );
        // And the slot before it is 21:00 local, the same day.
        assert_eq!(
            previous_slot(now, &tz, 6, time(3, 0, 0, 0)),
            at("2026-12-12T14:00:00Z")
        );
    }

    #[test]
    fn previous_slot_is_at_or_before_now() {
        let tz = TimeZone::UTC;
        let start = time(3, 0, 0, 0);
        // On a slot: that slot.
        let on = at("2026-12-12T09:00:00Z");
        assert_eq!(previous_slot(on, &tz, 6, start), on);
        // Just after midnight: yesterday's 21:00.
        assert_eq!(
            previous_slot(at("2026-12-12T00:10:00Z"), &tz, 6, start),
            at("2026-12-11T21:00:00Z")
        );
        // Daily before the start time: yesterday's.
        assert_eq!(
            previous_slot(at("2026-12-12T02:59:00Z"), &tz, 24, start),
            at("2026-12-11T03:00:00Z")
        );
    }

    #[test]
    fn previous_slot_on_dst_days() {
        let tz = TimeZone::get("America/New_York").unwrap();
        let start = time(2, 30, 0, 0);
        // The skipped 02:30 counts from 03:30 EDT (07:30Z) on.
        assert_eq!(
            previous_slot(at("2026-03-08T07:29:00Z"), &tz, 24, start),
            at("2026-03-07T07:30:00Z")
        );
        assert_eq!(
            previous_slot(at("2026-03-08T07:30:00Z"), &tz, 24, start),
            at("2026-03-08T07:30:00Z")
        );
        // The repeated 01:30 is one slot, the earlier one.
        let fall = time(1, 30, 0, 0);
        assert_eq!(
            previous_slot(at("2026-11-01T07:00:00Z"), &tz, 24, fall),
            at("2026-11-01T05:30:00Z")
        );
    }

    #[test]
    fn next_slot_on_dst_days() {
        let tz = TimeZone::get("America/New_York").unwrap();
        // 8 March 2026: 02:00 EST jumps to 03:00 EDT, so 02:30 does not
        // exist and moves forward to 03:30 EDT (07:30 UTC).
        let before = at("2026-03-08T05:00:00Z"); // 00:00 EST
        assert_eq!(
            next_slot(before, &tz, 24, time(2, 30, 0, 0)),
            at("2026-03-08T07:30:00Z")
        );
        // 1 November 2026: 01:30 happens twice; the earlier (EDT) counts,
        // and the repeat is not a second slot.
        let fall = at("2026-11-01T04:00:00Z"); // 00:00 EDT
        let first = next_slot(fall, &tz, 24, time(1, 30, 0, 0));
        assert_eq!(first, at("2026-11-01T05:30:00Z"));
        assert_eq!(
            next_slot(first, &tz, 24, time(1, 30, 0, 0)),
            at("2026-11-02T06:30:00Z")
        );
    }
}
