//! Backup slot times: `start + k × every` hours within the day, in the
//! site time zone. Pure; the scheduler and the status card both use it.

use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::TimeZone;

/// The first slot strictly after `now`. A local time that a DST change
/// skips or repeats resolves with jiff's compatible disambiguation (a
/// skipped time moves forward by the gap, a repeated one takes the earlier
/// instant). `every_hours` divides 24 (1, 6, 12 or 24).
pub fn next_slot(now: Timestamp, tz: &TimeZone, every_hours: u8, start: Time) -> Timestamp {
    let every = i8::try_from(every_hours.clamp(1, 24)).unwrap_or(24);
    let today = tz.to_datetime(now).date();
    // Today's slots, then the next day's: a later slot is always among them.
    let mut day = today;
    for _ in 0..3 {
        let mut hour = start.hour() % every;
        let mut best: Option<Timestamp> = None;
        while hour < 24 {
            let local = day.at(hour, start.minute(), 0, 0);
            if let Ok(at) = tz.to_timestamp(local)
                && at > now
                && best.is_none_or(|b| at < b)
            {
                best = Some(at);
            }
            hour += every;
        }
        if let Some(at) = best {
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
