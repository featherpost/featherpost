//! The line chart of page views, drawn by the server: the last 30 days as
//! a solid line over a light area, the 30 days before as a dashed line,
//! today's unfinished segment dotted. Only SVG attributes and class names
//! (the admin policy allows no inline style); the page lays the axis
//! labels and the hover columns out with CSS.

use jiff::civil::Date;
use minijinja::{Value, context};

use super::text;
use crate::render::i18n::{self, Locale};
use crate::services::views::Period;

/// The SVG box: 600 × 200, stretched to the page width.
const WIDTH: f64 = 600.0;
const HEIGHT: f64 = 200.0;
/// The right half of the columns opens its tip leftwards, so it stays on
/// a phone's screen.
const END_COLUMNS: usize = 15;

/// The top of the axis and its step: the smallest step of 1, 2 or 5 × 10ᵏ
/// that reaches `max` in at most four steps; `max` is taken as at least 4.
pub(super) fn axis(max: i64) -> (i64, i64) {
    let max = max.max(4);
    let mut power = 1_i64;
    loop {
        for unit in [1, 2, 5] {
            let step = unit * power;
            let steps = max / step + i64::from(max % step != 0);
            if steps <= 4 {
                return (steps.saturating_mul(step), step);
            }
        }
        power = power.saturating_mul(10);
    }
}

/// How `now` compares with `before`: direction (`up`, `down` or `same`)
/// and the rounded percent. `None` without a number before, or with 0.
pub(super) fn change(now: i64, before: Option<i64>) -> Option<(&'static str, i64)> {
    let before = before.filter(|b| *b > 0)?;
    // Views stay far below 2^52, and a percent fits easily in an i64.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let percent = (((now - before) as f64) * 100.0 / before as f64).round() as i64;
    let direction = match percent {
        p if p > 0 => "up",
        p if p < 0 => "down",
        _ => "same",
    };
    Some((direction, percent.abs()))
}

/// A day without the year: `12/12` or `Dec 12`.
pub(super) fn short_date(locale: Locale, date: Date) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    match locale {
        Locale::Vi => format!("{}/{}", date.day(), date.month()),
        Locale::En => {
            let month = usize::try_from(date.month() - 1).unwrap_or(0);
            format!("{} {}", MONTHS[month], date.day())
        }
    }
}

/// `{name}` placeholders of catalog entry `key` filled from `values`.
pub(super) fn fill(locale: Locale, key: &str, values: &[(&str, String)]) -> String {
    i18n::fill(&text(locale, key), |name| {
        values
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.clone())
    })
}

/// "12 lượt" / "12 views", "1 view".
pub(super) fn views_text(locale: Locale, n: i64) -> String {
    let key = if n == 1 {
        "stats.views_one"
    } else {
        "stats.views_n"
    };
    fill(locale, key, &[("n", count(locale, n))])
}

/// A count with the locale's separators.
pub(super) fn count(locale: Locale, n: i64) -> String {
    i18n::group_digits(locale, n.unsigned_abs())
}

/// A coordinate with at most one decimal, without a trailing `.0`.
fn num(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{rounded:.0}")
    } else {
        format!("{rounded:.1}")
    }
}

// Day indexes and views are far below 2^52: exact as f64.
#[allow(clippy::cast_precision_loss)]
fn x_of(index: usize, len: usize) -> f64 {
    index as f64 * WIDTH / (len.max(2) - 1) as f64
}

// Day indexes and views are far below 2^52: exact as f64.
#[allow(clippy::cast_precision_loss)]
fn y_of(views: i64, top: i64) -> f64 {
    HEIGHT - views as f64 * HEIGHT / top as f64
}

fn points(values: &[(usize, i64)], len: usize, top: i64) -> String {
    values
        .iter()
        .map(|(i, v)| format!("{},{}", num(x_of(*i, len)), num(y_of(*v, top))))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The chart of `period` for a page template.
pub(super) fn chart(locale: Locale, period: &Period) -> Value {
    let days = &period.days;
    let len = days.len();
    let last = len.saturating_sub(1);
    // Where the line starts: the first day the numbers cover, or the
    // whole range when nothing was counted yet.
    let first = period
        .start
        .and_then(|start| days.iter().position(|(date, _)| *date >= start))
        .unwrap_or(if period.start.is_some() { last } else { 0 });
    let previous = period.previous.as_deref();
    let max = days[first..]
        .iter()
        .map(|(_, v)| *v)
        .chain(previous.into_iter().flatten().map(|(_, v)| *v))
        .max()
        .unwrap_or(0);
    let (top, step) = axis(max);

    let indexed: Vec<(usize, i64)> = days.iter().map(|(_, v)| *v).enumerate().collect();
    let before_today = last.saturating_sub(1);
    let line = (first <= before_today).then(|| points(&indexed[first..=before_today], len, top));
    let today_line = points(&indexed[before_today.max(first)..], len, top);
    // A single day (a post published today) is a dot, not a line.
    let dot = (first == last).then(|| (num(x_of(last, len)), num(y_of(days[last].1, top))));
    let area = format!(
        "M{},{} L{} L{},{} Z",
        num(x_of(first, len)),
        num(HEIGHT),
        points(&indexed[first..], len, top),
        num(x_of(last, len)),
        num(HEIGHT),
    );
    let previous_line = previous.map(|prev| {
        let indexed: Vec<(usize, i64)> = prev.iter().map(|(_, v)| *v).enumerate().collect();
        points(&indexed, len, top)
    });

    let y_ticks: Vec<String> = (0..=top / step)
        .rev()
        .map(|i| count(locale, i * step))
        .collect();
    // Each label sits under its own day: `at` is the day's index, which
    // the page turns into a class placing it in a 30-column grid.
    let x_labels: Vec<Value> = [0, 7, 14, 21, last]
        .iter()
        .filter_map(|i| days.get(*i).map(|(date, _)| (*i, *date)))
        .map(|(i, date)| {
            let label = if i == last {
                text(locale, "stats.today_axis")
            } else {
                short_date(locale, date)
            };
            context! { at => i, text => label }
        })
        .collect();

    let columns: Vec<Value> = days
        .iter()
        .enumerate()
        .map(|(i, (date, views))| {
            let date_text = if i == last {
                text(locale, "stats.today_point")
            } else {
                match locale {
                    Locale::Vi => format!("{}/{}", short_date(locale, *date), date.year()),
                    Locale::En => format!("{}, {}", short_date(locale, *date), date.year()),
                }
            };
            let previous_text = previous.and_then(|prev| prev.get(i)).map(|(d, v)| {
                fill(
                    locale,
                    if *v == 1 { "stats.previous_tip_one" } else { "stats.previous_tip" },
                    &[("date", short_date(locale, *d)), ("n", count(locale, *v))],
                )
            });
            context! {
                date_text => date_text,
                views => count(locale, *views),
                views_text => views_text(locale, *views),
                previous_views => previous.and_then(|prev| prev.get(i)).map(|(_, v)| count(locale, *v)),
                previous_text => previous_text,
                counted => i >= first,
                end => i + END_COLUMNS >= len,
            }
        })
        .collect();

    let range = |list: &[(Date, i64)]| {
        fill(
            locale,
            "stats.range",
            &[
                ("from", short_date(locale, list[0].0)),
                ("to", short_date(locale, list[list.len() - 1].0)),
            ],
        )
    };
    let legend_previous = previous.filter(|p| !p.is_empty()).map(range);
    // The first of the highest days; none while every day is 0.
    let peak = days[first..]
        .iter()
        .rev()
        .max_by_key(|(_, v)| *v)
        .filter(|(_, v)| *v > 0)
        .map(|(day, views)| {
            fill(
                locale,
                "stats.summary_peak",
                &[
                    ("peak", views_text(locale, *views)),
                    ("peak_day", short_date(locale, *day)),
                ],
            )
        })
        .unwrap_or_default();
    // The days the line draws.
    let total: i64 = days[first..].iter().map(|(_, v)| v).sum();
    let summary = fill(
        locale,
        "stats.summary",
        &[
            ("from", short_date(locale, days[first].0)),
            (
                "previous",
                if previous.is_some() {
                    text(locale, "stats.summary_previous")
                } else {
                    String::new()
                },
            ),
            ("peak", peak),
            ("total", views_text(locale, total)),
        ],
    );

    context! {
        view_box => format!("0 0 {} {}", num(WIDTH), num(HEIGHT)),
        line => line,
        today_line => today_line,
        dot => dot.map(|(x, y)| context! { x => x, y => y }),
        area => area,
        previous_line => previous_line,
        y_ticks => y_ticks,
        x_labels => x_labels,
        days => columns,
        legend_previous => legend_previous,
        summary => summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::ToSpan;

    fn period(values: &[i64], start: Option<usize>, previous: bool) -> Period {
        let today = jiff::civil::date(2026, 12, 21);
        let days: Vec<(Date, i64)> = values
            .iter()
            .enumerate()
            .map(|(i, v)| (today.saturating_sub((29 - i as i64).days()), *v))
            .collect();
        let previous = previous.then(|| {
            days.iter()
                .map(|(d, v)| (d.saturating_sub(30.days()), *v))
                .collect::<Vec<_>>()
        });
        Period {
            today: values[29],
            last_7_days: values[23..].iter().sum(),
            last_30_days: values.iter().sum(),
            start: start.map(|i| days[i].0),
            previous_7_days: None,
            previous_30_days: previous.as_ref().map(|p| p.iter().map(|(_, v)| v).sum()),
            previous,
            days,
        }
    }

    fn attr(value: &Value, name: &str) -> Value {
        value.get_attr(name).unwrap()
    }

    #[test]
    fn axis_uses_round_steps() {
        assert_eq!(axis(0), (4, 1));
        assert_eq!(axis(4), (4, 1));
        assert_eq!(axis(13), (15, 5));
        assert_eq!(axis(38), (40, 10));
        assert_eq!(axis(296), (300, 100));
    }

    #[test]
    fn change_rounds_and_needs_a_base() {
        assert_eq!(change(122, Some(100)), Some(("up", 22)));
        assert_eq!(change(81, Some(100)), Some(("down", 19)));
        assert_eq!(change(100, Some(100)), Some(("same", 0)));
        assert_eq!(change(5, Some(0)), None);
        assert_eq!(change(5, None), None);
    }

    #[test]
    fn the_line_starts_on_the_first_counted_day() {
        let chart = chart(Locale::Vi, &period(&[3; 30], Some(20), false));
        let line = attr(&chart, "line").to_string();
        assert_eq!(line.split(' ').count(), 9, "{line}");
        let days = attr(&chart, "days");
        let day = |i: usize| days.get_item(&Value::from(i)).unwrap();
        assert!(!attr(&day(19), "counted").is_true());
        assert!(attr(&day(20), "counted").is_true());
        assert!(attr(&chart, "previous_line").is_none());
    }

    #[test]
    fn points_scale_to_the_axis() {
        let mut values = [10; 30];
        values[0] = 40;
        let chart = chart(Locale::Vi, &period(&values, Some(0), true));
        let line = attr(&chart, "line").to_string();
        let mut pts = line.split(' ');
        assert_eq!(pts.next(), Some("0,0"));
        assert_eq!(pts.next(), Some("20.7,150"));
        let ticks: Vec<String> = attr(&chart, "y_ticks")
            .try_iter()
            .unwrap()
            .map(|v| v.to_string())
            .collect();
        assert_eq!(ticks, ["40", "30", "20", "10", "0"]);
        assert!(
            attr(&chart, "previous_line")
                .to_string()
                .starts_with("0,0 ")
        );
        let today = attr(&chart, "today_line").to_string();
        assert_eq!(today, "579.3,150 600,150");
    }

    #[test]
    fn the_axis_survives_huge_numbers() {
        assert!(axis(i64::MAX).1 > 0);
    }

    #[test]
    fn an_empty_chart_names_no_peak() {
        let chart = chart(Locale::Vi, &period(&[0; 30], None, false));
        let summary = attr(&chart, "summary").to_string();
        assert!(!summary.contains("{peak}"), "{summary}");
        assert!(summary.ends_with("Tổng 0 lượt."), "{summary}");
        assert!(!summary.contains("Cao nhất"), "{summary}");
    }

    #[test]
    fn the_peak_is_the_first_highest_day_and_the_total_follows_the_line() {
        let mut values = [0; 30];
        values[5] = 9; // before the line: left out
        values[22] = 4;
        values[25] = 4;
        let chart = chart(Locale::Vi, &period(&values, Some(20), false));
        let summary = attr(&chart, "summary").to_string();
        assert!(summary.contains("Cao nhất 4 lượt ngày 14/12"), "{summary}");
        assert!(summary.ends_with("Tổng 8 lượt."), "{summary}");
    }

    #[test]
    fn x_labels_sit_under_their_days() {
        let chart = chart(Locale::Vi, &period(&[1; 30], Some(0), false));
        let at: Vec<i64> = attr(&chart, "x_labels")
            .try_iter()
            .unwrap()
            .map(|l| i64::try_from(attr(&l, "at")).unwrap())
            .collect();
        assert_eq!(at, [0, 7, 14, 21, 29]);
    }

    #[test]
    fn one_view_is_singular_in_english() {
        assert_eq!(views_text(Locale::En, 1), "1 view");
        assert_eq!(views_text(Locale::En, 2), "2 views");
        assert_eq!(views_text(Locale::Vi, 1), "1 lượt");
    }

    #[test]
    fn a_single_day_is_a_dot() {
        let mut values = [0; 30];
        values[29] = 4;
        let chart = chart(Locale::Vi, &period(&values, Some(29), false));
        let dot = attr(&chart, "dot");
        assert_eq!(attr(&dot, "x").to_string(), "600");
        assert_eq!(attr(&dot, "y").to_string(), "0");
        assert!(attr(&chart, "line").is_none());
        let longer = chart_of(&values, Some(20));
        assert!(attr(&longer, "dot").is_none());
    }

    fn chart_of(values: &[i64], start: Option<usize>) -> Value {
        chart(Locale::Vi, &period(values, start, false))
    }

    #[test]
    fn dates_follow_the_locale() {
        let date = jiff::civil::date(2026, 12, 6);
        assert_eq!(short_date(Locale::Vi, date), "6/12");
        assert_eq!(short_date(Locale::En, date), "Dec 6");
    }
}
