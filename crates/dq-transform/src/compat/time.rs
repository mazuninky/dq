//! Times as jq has them: seconds since 1970, or an array of year, month from
//! zero, day, hours, minutes, seconds, day of the week and of the year.
//!
//! Only the local time zone is asked of jaq; formats are the C library's.

use std::iter::Peekable;
use std::str::Chars;

use jaq_json::{Error, Val, ValR};

use super::errors::message;
use super::number::{double, num};

const SECONDS_A_DAY: i64 = 86_400;
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A broken-down time.
#[derive(Clone, Debug, Default, PartialEq)]
struct Time {
    year: i64,
    /// From zero.
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    /// From Sunday, zero.
    weekday: i64,
    /// From zero.
    yearday: i64,
}

/// Days from 1970-01-01 to the first of `month` (from zero) of `year`.
fn days_before(year: i64, month: i64) -> i64 {
    // Years begin in March here, so that the leap day is their last.
    let (year, month) = (year + month.div_euclid(12), month.rem_euclid(12));
    let (year, month) = if month < 2 {
        (year - 1, month + 10)
    } else {
        (year, month - 2)
    };
    let days = 365 * year + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400);
    days + (153 * month + 2) / 5 - 719_468
}

impl Time {
    fn from_seconds(seconds: i64) -> Self {
        let days = seconds.div_euclid(SECONDS_A_DAY);
        let rest = seconds.rem_euclid(SECONDS_A_DAY);
        // A year too early at first: one before 1970 may have had 365 days,
        // one after it 366.
        let mut year = 1970 + days.div_euclid(if days < 0 { 365 } else { 366 });
        while days_before(year + 1, 0) <= days {
            // At most a day a year is missing, so a jump lands before the end.
            year += ((days - days_before(year, 0)) / 366).max(1);
        }
        let yearday = days - days_before(year, 0);
        let month = (0..12)
            .rev()
            .find(|&month| days_before(year, month) <= days)
            .unwrap_or(0);
        Self {
            year,
            month,
            day: days - days_before(year, month) + 1,
            hour: rest / 3600,
            minute: rest / 60 % 60,
            second: rest % 60,
            weekday: (days + 4).rem_euclid(7),
            yearday,
        }
    }

    /// As UTC. Fields out of their range count on.
    fn seconds(&self) -> i64 {
        let days = days_before(self.year, self.month) + self.day - 1;
        days * SECONDS_A_DAY + self.hour * 3600 + self.minute * 60 + self.second
    }

    /// The fields of `v`; those that are not there are zero.
    fn from_val(v: &Val, refusal: &str) -> Result<Self, Error> {
        let Val::Arr(items) = v else {
            return Err(message(refusal));
        };
        let mut fields = [0; 8];
        for (field, item) in fields.iter_mut().zip(items.iter()) {
            let n = double(item).filter(|n| !n.is_nan());
            let n = n.ok_or_else(|| message(refusal))?;
            *field = i64::from(n as i32);
        }
        let [year, month, day, hour, minute, second, weekday, yearday] = fields;
        Ok(Self {
            year: if items.is_empty() { 1900 } else { year },
            month,
            day,
            hour,
            minute,
            second,
            weekday,
            yearday,
        })
    }

    fn to_vals(&self, fraction: f64) -> Vec<Val> {
        let whole = |n: i64| num(n as f64);
        vec![
            whole(self.year),
            whole(self.month),
            whole(self.day),
            whole(self.hour),
            whole(self.minute),
            num(self.second as f64 + fraction),
            whole(self.weekday),
            whole(self.yearday),
        ]
    }

    /// The day of the week and of the year of a date that was read, with
    /// what jq makes of a day zero.
    fn complete(&mut self) {
        let (century, mut year) = (self.year / 100, self.year % 100);
        if self.month < 2 {
            year -= 1;
        }
        let month = match self.month - 1 {
            month if month < 1 => month + 12,
            month => month,
        };
        let days = self.day + (13 * month - 1).div_euclid(5) + year + year.div_euclid(4);
        self.weekday = (days + century / 4 - 2 * century).rem_euclid(7);
        let first = days_before(self.year, self.month) - days_before(self.year, 0);
        self.yearday = first + self.day - 1;
    }

    /// The year and the number of the ISO week.
    fn week(&self) -> (i64, i64) {
        let monday = |year| {
            let fourth = days_before(year, 0) + 3;
            fourth - (fourth + 3).rem_euclid(7)
        };
        let day = days_before(self.year, 0) + self.yearday;
        let year = match self.year {
            year if day < monday(year) => year - 1,
            year if day >= monday(year + 1) => year + 1,
            year => year,
        };
        (year, (day - monday(year)) / 7 + 1)
    }
}

/// `gmtime`.
pub(super) fn from_seconds(v: &Val) -> ValR {
    let Some(seconds) = double(v) else {
        return Err(message("gmtime() requires numeric inputs"));
    };
    let (seconds, fraction) = split_seconds(seconds)?;
    let time = Time::from_seconds(seconds);
    Ok(time.to_vals(fraction).into_iter().collect())
}

/// Whole seconds, and the part of one that is shown with them.
fn split_seconds(seconds: f64) -> Result<(i64, f64), Error> {
    // The years of the C library are 32 bits wide.
    if seconds.abs() > 6.7e16 {
        return Err(message(
            "error converting number of seconds since epoch to datetime",
        ));
    }
    Ok((seconds as i64, seconds - seconds.floor()))
}

/// So many years the calendar repeats after, and their seconds.
const ERA: i64 = 400;
const SECONDS_AN_ERA: i64 = 146_097 * SECONDS_A_DAY;

/// The years the time zones are asked for as they are; another year is one of
/// these an era or more away.
const YEARS: std::ops::Range<i64> = -9000..9000;

/// How many eras `year` is away from one that can be asked for.
fn eras(year: i64) -> i64 {
    if YEARS.contains(&year) {
        0
    } else {
        (year - 2000).div_euclid(ERA)
    }
}

/// The time `v`, seconds or an array, in a form that the local time zone can
/// be asked for: with whole numbers, in a year that is not too far away.
/// `null` when `v` is no time.
pub(super) fn askable(v: &Val) -> ValR {
    let whole = |n: i64| isize::try_from(n).map_or(Val::Null, Val::from);
    if let Some(seconds) = double(v) {
        let (seconds, _) = split_seconds(seconds)?;
        let eras = eras(Time::from_seconds(seconds).year);
        return Ok(whole(seconds - eras * SECONDS_AN_ERA));
    }
    let Ok(time) = Time::from_val(v, "") else {
        return Ok(Val::Null);
    };
    let time = Time::from_seconds(time.seconds());
    let year = time.year - eras(time.year) * ERA;
    let fields = [
        year,
        time.month,
        time.day,
        time.hour,
        time.minute,
        time.second,
    ];
    Ok(fields.into_iter().map(whole).collect())
}

/// The local time `v` of what [`askable`] made of `seconds`, as that of
/// `seconds` itself.
pub(super) fn restore(v: &Val, seconds: &Val) -> ValR {
    let mut time = Time::from_val(v, "localtime() failed")?;
    let (seconds, fraction) = split_seconds(double(seconds).unwrap_or(0.0))?;
    time.year += eras(Time::from_seconds(seconds).year) * ERA;
    Ok(time.to_vals(fraction).into_iter().collect())
}

/// `mktime`.
pub(super) fn to_seconds(v: &Val) -> ValR {
    if !matches!(v, Val::Arr(_)) {
        return Err(message("mktime requires array inputs"));
    }
    match Time::from_val(v, "mktime requires parsed datetime inputs")?.seconds() {
        -1 => Err(message("invalid gmtime representation")),
        seconds => Ok(num(seconds as f64)),
    }
}

/// `strftime` for UTC, `strflocaltime` when `zone` gives name and offset of
/// the local zone.
pub(super) fn format(v: &Val, spec: &Val, zone: Option<&str>) -> ValR {
    let name = match zone {
        None => "strftime/1",
        Some(_) => "strflocaltime/1",
    };
    let refusal = format!("{name} requires parsed datetime inputs");
    let broken_down;
    let v = match v {
        Val::Num(_) => {
            broken_down = from_seconds(v)?;
            &broken_down
        }
        v => v,
    };
    let (Val::Arr(_), Val::TStr(spec)) = (v, spec) else {
        return Err(message(match v {
            Val::Arr(_) => format!("{name} requires a string format"),
            _ => refusal,
        }));
    };
    // Fields out of their range are brought into it, the two days follow.
    let time = Time::from_seconds(Time::from_val(v, &refusal)?.seconds());
    let spec = String::from_utf8_lossy(spec);
    let mut out = String::new();
    write(&mut out, &time, &spec, zone.unwrap_or("UTC +0000"));
    // This is the room jq has for the result.
    if out.len() >= spec.len() + 100 {
        return Err(message(format!("{name}: unknown system failure")));
    }
    Ok(Val::utf8_str(out))
}

fn write(out: &mut String, time: &Time, spec: &str, zone: &str) {
    let mut spec = spec.chars();
    while let Some(c) = spec.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut pad = None;
        let conversion = loop {
            match spec.next() {
                Some('E' | 'O') => {}
                Some(c @ ('-' | '_' | '0')) => pad = Some(c),
                c => break c,
            }
        };
        let Some(conversion) = conversion else {
            if pad.is_none() {
                out.push('%');
            }
            return;
        };
        write_field(out, time, conversion, pad, zone);
    }
}

fn write_field(out: &mut String, time: &Time, conversion: char, pad: Option<char>, zone: &str) {
    let mut number = |n: i64, width: usize, fill: char| {
        out.push_str(&match pad.unwrap_or(fill) {
            '-' => format!("{n}"),
            '_' => format!("{n:width$}"),
            _ => format!("{n:0width$}"),
        });
    };
    let twelve = (time.hour + 11) % 12 + 1;
    let monday = (time.weekday + 6) % 7;
    let day_name = DAYS[time.weekday as usize % 7];
    let month_name = MONTHS[time.month as usize % 12];
    let (zone_name, offset) = zone.rsplit_once(' ').unwrap_or((zone, ""));
    match conversion {
        'C' => number(time.year.div_euclid(100), 2, '0'),
        'd' => number(time.day, 2, '0'),
        'e' => number(time.day, 2, '_'),
        'G' => number(time.week().0, 4, '0'),
        'g' => number(time.week().0.rem_euclid(100), 2, '0'),
        'H' => number(time.hour, 2, '0'),
        'I' => number(twelve, 2, '0'),
        'j' => number(time.yearday + 1, 3, '0'),
        'k' => number(time.hour, 2, '_'),
        'l' => number(twelve, 2, '_'),
        'M' => number(time.minute, 2, '0'),
        'm' => number(time.month + 1, 2, '0'),
        'S' => number(time.second, 2, '0'),
        's' => number(time.seconds() - offset_seconds(offset), 1, '0'),
        'U' => number((time.yearday + 7 - time.weekday) / 7, 2, '0'),
        'u' => number(monday + 1, 1, '0'),
        'V' => number(time.week().1, 2, '0'),
        'W' => number((time.yearday + 7 - monday) / 7, 2, '0'),
        'w' => number(time.weekday, 1, '0'),
        'Y' => number(time.year, 4, '0'),
        'y' => number(time.year.rem_euclid(100), 2, '0'),
        'A' => out.push_str(day_name),
        'a' => out.push_str(&day_name[..3]),
        'B' => out.push_str(month_name),
        'b' | 'h' => out.push_str(&month_name[..3]),
        'n' => out.push('\n'),
        'p' => out.push_str(if time.hour < 12 { "AM" } else { "PM" }),
        't' => out.push('\t'),
        'Z' => out.push_str(zone_name),
        'z' => out.push_str(offset),
        '+' => write(out, time, "%a %b %e %H:%M:%S %Z %Y", zone),
        'c' => write(out, time, "%a %b %e %H:%M:%S %Y", zone),
        'D' => write(out, time, "%m/%d/%y", zone),
        'F' => write(out, time, "%Y-%m-%d", zone),
        'R' => write(out, time, "%H:%M", zone),
        'r' => write(out, time, "%I:%M:%S %p", zone),
        'T' | 'X' => write(out, time, "%H:%M:%S", zone),
        'v' => write(out, time, "%e-%b-%Y", zone),
        'x' => write(out, time, "%m/%d/%Y", zone),
        other => out.push(other),
    }
}

/// The seconds in an offset such as `+0130`.
fn offset_seconds(offset: &str) -> i64 {
    let n: i64 = offset.parse().unwrap_or(0);
    (n / 100 * 60 + n % 100) * 60
}

/// `strptime`.
pub(super) fn parse(v: &Val, spec: &Val) -> ValR {
    let (Val::TStr(text), Val::TStr(spec)) = (v, spec) else {
        return Err(message("strptime/1 requires string inputs and arguments"));
    };
    let (text, spec) = (String::from_utf8_lossy(text), String::from_utf8_lossy(spec));
    let mut reader = Reader {
        text: text.chars().peekable(),
        time: Time {
            year: 1900,
            ..Time::default()
        },
        century: None,
        afternoon: None,
    };
    let rest: Option<String> = reader
        .read(&spec)
        .map(|()| reader.text.clone().collect())
        .filter(|rest: &String| !rest.starts_with(|c: char| !c.is_ascii_whitespace()));
    let Some(rest) = rest else {
        return Err(message(format!(
            "date \"{text}\" does not match format \"{spec}\""
        )));
    };
    reader.time.complete();
    let mut fields = reader.time.to_vals(0.0);
    if !rest.is_empty() {
        fields.push(Val::from(rest));
    }
    Ok(fields.into_iter().collect())
}

struct Reader<'t> {
    text: Peekable<Chars<'t>>,
    time: Time,
    century: Option<i64>,
    afternoon: Option<bool>,
}

impl Reader<'_> {
    fn read(&mut self, spec: &str) -> Option<()> {
        let mut spec = spec.chars();
        while let Some(c) = spec.next() {
            if c.is_ascii_whitespace() {
                self.skip_space();
            } else if c != '%' {
                self.text.next_if_eq(&c)?;
            } else {
                let conversion = spec.find(|c| !matches!(c, 'E' | 'O'))?;
                self.field(conversion)?;
            }
        }
        Some(())
    }

    fn skip_space(&mut self) {
        while self.text.next_if(char::is_ascii_whitespace).is_some() {}
    }

    /// A number of up to `digits` digits from `least` to `most`.
    fn number(&mut self, digits: usize, least: i64, most: i64) -> Option<i64> {
        let mut n = None;
        for _ in 0..digits {
            let Some(digit) = self.text.peek().and_then(|c| c.to_digit(10)) else {
                break;
            };
            self.text.next();
            n = Some(n.unwrap_or(0) * 10 + i64::from(digit));
        }
        n.filter(|n| (least..=most).contains(n))
    }

    /// Which of `names` comes, whole or its first three letters.
    fn name(&mut self, names: &[&str]) -> Option<i64> {
        let word: String = self.text.clone().take(9).collect();
        let starts = |name: &str| {
            let head = word.get(..name.len());
            head.is_some_and(|head| head.eq_ignore_ascii_case(name))
        };
        let (i, length) = names.iter().enumerate().find_map(|(i, name)| {
            let length = [name.len(), 3].into_iter().find(|&n| starts(&name[..n]))?;
            Some((i as i64, length))
        })?;
        self.text.nth(length - 1);
        Some(i)
    }

    fn field(&mut self, conversion: char) -> Option<()> {
        match conversion {
            'A' | 'a' => {
                self.name(&DAYS)?;
            }
            'B' | 'b' | 'h' => self.time.month = self.name(&MONTHS)?,
            'C' => {
                let century = self.number(2, 0, 99)?;
                self.century = Some(century);
                self.time.year = century * 100;
            }
            'd' => self.time.day = self.number(2, 1, 31)?,
            'e' => {
                self.skip_space();
                self.time.day = self.number(2, 1, 31)?;
            }
            'H' => self.time.hour = self.number(2, 0, 23)?,
            'k' => {
                self.skip_space();
                self.time.hour = self.number(2, 0, 23)?;
            }
            'I' | 'l' => {
                self.skip_space();
                self.time.hour = self.number(2, 1, 12)? % 12;
                self.half_day();
            }
            'p' => {
                let first = self.text.next()?.to_ascii_uppercase();
                self.text.next().filter(|c| c.eq_ignore_ascii_case(&'M'))?;
                self.afternoon = Some(match first {
                    'A' => false,
                    'P' => true,
                    _ => return None,
                });
                self.half_day();
            }
            'j' => {
                let day = self.number(3, 1, 366)? - 1;
                let whole =
                    Time::from_seconds((days_before(self.time.year, 0) + day) * SECONDS_A_DAY);
                self.time.month = whole.month;
                self.time.day = whole.day;
            }
            'M' => self.time.minute = self.number(2, 0, 59)?,
            'm' => self.time.month = self.number(2, 1, 12)? - 1,
            'S' => self.time.second = self.number(2, 0, 60)?,
            's' => {
                self.time = Time::from_seconds(self.number(18, 0, i64::MAX)?);
            }
            'U' | 'W' | 'V' => {
                self.number(2, 0, 53)?;
            }
            'u' | 'w' => {
                self.number(1, 0, 7)?;
            }
            'Y' => self.time.year = self.number(4, 0, 9999)?,
            'y' => {
                let year = self.number(2, 0, 99)?;
                let century = self.century.unwrap_or(if year < 69 { 20 } else { 19 });
                self.time.year = century * 100 + year;
            }
            'z' => self.offset()?,
            'Z' => {
                for c in "GMT".chars() {
                    self.text.next_if_eq(&c)?;
                }
            }
            'n' | 't' => self.skip_space(),
            '%' => {
                self.text.next_if_eq(&'%')?;
            }
            '+' => self.read("%c")?,
            'c' => self.read("%a %b %e %H:%M:%S %Y")?,
            'D' => self.read("%m/%d/%y")?,
            'F' => self.read("%Y-%m-%d")?,
            'R' => self.read("%H:%M")?,
            'r' => self.read("%I:%M:%S %p")?,
            'T' | 'X' => self.read("%H:%M:%S")?,
            'v' => self.read("%e-%b-%Y")?,
            'x' => self.read("%m/%d/%Y")?,
            _ => return None,
        }
        Some(())
    }

    fn half_day(&mut self) {
        if self.afternoon == Some(true) && self.time.hour < 12 {
            self.time.hour += 12;
        }
    }

    /// An offset from UTC. jq reads it and leaves the time as it is.
    fn offset(&mut self) -> Option<()> {
        if self.text.next_if_eq(&'Z').is_some() {
            return Some(());
        }
        self.text.next_if(|c| matches!(c, '+' | '-'))?;
        self.number(2, 0, 99)?;
        self.text.next_if_eq(&':');
        if self.text.peek().is_some_and(char::is_ascii_digit) {
            self.number(2, 0, 59)?;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::print::to_json;
    use super::super::read;
    use super::*;

    fn text(s: &str) -> Val {
        Val::from(s.to_owned())
    }

    fn formatted(seconds: f64, spec: &str) -> Val {
        format(&num(seconds), &text(spec), None).unwrap()
    }

    #[test]
    fn seconds_and_fields() {
        for (seconds, fields) in [
            ("0", "[1970,0,1,0,0,0,4,0]"),
            ("1425599507.25", "[2015,2,5,23,51,47.25,4,63]"),
            ("951782400", "[2000,1,29,0,0,0,2,59]"),
            ("-1.5", "[1969,11,31,23,59,59.5,3,364]"),
            ("1e12", "[33658,8,27,1,46,40,5,269]"),
        ] {
            let seconds = read::parse(seconds.as_bytes()).unwrap();
            let time = from_seconds(&seconds).unwrap();
            assert_eq!(to_json(&time), fields.as_bytes());
        }
        let time = read::parse(b"[2024,1,30,25,61,61]").unwrap();
        assert_eq!(to_json(&to_seconds(&time).unwrap()), b"1709344921");
    }

    #[test]
    fn years_long_ago() {
        for (seconds, fields) in [
            ("-1", "[1969,11,31,23,59,59,3,364]"),
            ("-31536001", "[1968,11,31,23,59,59,2,365]"),
            ("-14000000000", "[1526,4,11,23,6,40,2,130]"),
            ("-62135596800", "[1,0,1,0,0,0,1,0]"),
        ] {
            let time = from_seconds(&read::parse(seconds.as_bytes()).unwrap()).unwrap();
            assert_eq!(to_json(&time), fields.as_bytes());
        }
    }

    #[test]
    fn a_time_the_zone_can_be_asked_for() {
        for (time, asked) in [
            ("1767225661.75", "1767225661"),
            // The year 33658 is 79 eras after 2058.
            ("1e12", "2800316800"),
            ("[2026,0,1,0,0,0.5,4,0]", "[2026,0,1,0,0,0]"),
            ("[2025,12,1,24,60,60,0,0]", "[2026,0,2,1,1,0]"),
            ("[33658,8,27,1,46,40,5,269]", "[2058,8,27,1,46,40]"),
            ("\"x\"", "null"),
            ("[1,\"x\"]", "null"),
        ] {
            let time = read::parse(time.as_bytes()).unwrap();
            assert_eq!(to_json(&askable(&time).unwrap()), asked.as_bytes());
        }
        let local = read::parse(b"[2058,8,27,1,46,40,5,269]").unwrap();
        let back = restore(&local, &num(1e12)).unwrap();
        assert_eq!(to_json(&back), b"[33658,8,27,1,46,40,5,269]");
        assert!(askable(&num(1e300)).is_err());
    }

    #[test]
    fn formats() {
        for (spec, expected) in [
            ("%A %a %B %b %h", "Thursday Thu March Mar Mar"),
            ("%Y-%m-%dT%H:%M:%SZ", "2015-03-05T23:51:47Z"),
            ("%j %U %W %V %G %g %u %w", "064 09 09 10 2015 15 4 4"),
            ("%e|%k|%l|%I|%p", " 5|23|11|11|PM"),
            (
                "%c|%x|%Z|%z",
                "Thu Mar  5 23:51:47 2015|03/05/2015|UTC|+0000",
            ),
            ("%r %D %C %y", "11:51:47 PM 03/05/15 20 15"),
            ("%-d|%_d|%%|%Q|%", "5| 5|%|Q|%"),
        ] {
            assert_eq!(formatted(1_425_599_507.9, spec), text(expected));
        }
    }

    #[test]
    fn texts_are_read_by_a_format() {
        for (date, spec, expected) in [
            ("10:15", "%H:%M", "[1900,0,0,10,15,0,6,-1]"),
            ("5 March 99", "%d %B %y", "[1999,2,5,0,0,0,5,63]"),
            ("12 AM", "%I %p", "[1900,0,0,0,0,0,6,-1]"),
            ("12:31:07 PM", "%r", "[1900,0,0,12,31,7,6,-1]"),
            ("2015 064", "%Y %j", "[2015,2,5,0,0,0,4,63]"),
            ("2020-02-30 x", "%F", "[2020,1,30,0,0,0,0,60,\" x\"]"),
        ] {
            let time = parse(&text(date), &text(spec)).unwrap();
            assert_eq!(to_json(&time), expected.as_bytes(), "{date}");
        }
    }

    #[test]
    fn what_is_no_time_is_refused() {
        let cases = [
            (
                parse(&text("2020-13-01"), &text("%F")),
                "date \"2020-13-01\" does not match format \"%F\"",
            ),
            (
                parse(&Val::Null, &text("%F")),
                "strptime/1 requires string inputs and arguments",
            ),
            (to_seconds(&text("x")), "mktime requires array inputs"),
            (from_seconds(&text("x")), "gmtime() requires numeric inputs"),
            (
                format(&text("x"), &text("%F"), None),
                "strftime/1 requires parsed datetime inputs",
            ),
            (
                format(&Val::from(1_usize), &Val::Null, Some("CET +0100")),
                "strflocaltime/1 requires a string format",
            ),
        ];
        for (result, expected) in cases {
            assert_eq!(result, Err(message(expected)));
        }
    }
}
