//! Dates and times that somebody chooses piece by piece, in the fields of `date_select`.

use std::ops::Range;

/// The pieces, in the order of their numbers in the names of parameters.
pub(crate) const PIECES: [&str; 6] = ["year", "month", "day", "hour", "minute", "second"];

/// What a form has sent for a date or time.
#[derive(Debug, Default)]
pub(crate) struct Pieces {
    chosen: [Option<String>; 6],
    /// Those that go without saying, such as the day if only a month is to be chosen. If there is
    /// nothing else, nobody has chosen anything.
    implied: [Option<String>; 6],
}

impl Pieces {
    /// What the parameter for a piece is called: `born_on(1i)` for the year. One that is implied
    /// ends in `d`.
    pub fn param(name: &str, piece: usize, is_implied: bool) -> String {
        let (name, end) = name.strip_suffix(']').map_or((name, ""), |name| (name, "]"));
        format!("{name}({}{}){end}", piece + 1, if is_implied { 'd' } else { 'i' })
    }

    /// The other way around: `born_on`, the piece, and whether it's implied.
    pub fn of_param(param: &str) -> Option<(&str, usize, bool)> {
        let (name, piece) = param.strip_suffix(')')?.rsplit_once('(')?;
        let number: usize = piece.strip_suffix(['i', 'd'])?.parse().ok()?;
        let index = number.checked_sub(1).filter(|index| *index < PIECES.len() && !name.is_empty())?;
        Some((name, index, piece.ends_with('d')))
    }

    pub fn set(&mut self, piece: usize, is_implied: bool, text: &str) {
        let pieces = if is_implied { &mut self.implied } else { &mut self.chosen };
        pieces[piece] = Some(text.trim().to_string());
    }

    /// `2026-12-29`, `10:30`, or both with a `T` in between, as other fields for them write it.
    ///
    /// It's empty if nobody has chosen anything. If something is missing, that shows (`2026--29`),
    /// so that it's a mistake and not another date.
    pub fn join(&self) -> String {
        if self.chosen.iter().flatten().all(String::is_empty) {
            return String::new();
        }
        let piece = |i: usize| self.chosen[i].as_deref().or(self.implied[i].as_deref());
        let text = |i: usize| piece(i).filter(|text| !text.is_empty()).map(|text| format!("{text:0>2}")).unwrap_or_default();
        let join = |range: Range<usize>, separator: &str| {
            let last = range.clone().rev().find(|i| piece(*i).is_some())?;
            Some((range.start..=last).map(text).collect::<Vec<_>>().join(separator))
        };
        [join(0..3, "-"), join(3..6, ":")].into_iter().flatten().collect::<Vec<_>>().join("T")
    }

    /// The numbers in such a text, whether it's a date or not.
    pub fn split(text: &str) -> [Option<u32>; 6] {
        let (date, time) = match text.split_once(['T', ' ']) {
            Some(both) => both,
            None if text.contains(':') => ("", text),
            None => (text, ""),
        };
        let mut numbers = [None; 6];
        for (start, part, separator) in [(0, date, '-'), (3, time, ':')] {
            for (i, number) in part.split(separator).take(3).enumerate() {
                numbers[start + i] = number.parse().ok();
            }
        }
        numbers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join(pieces: &[(usize, char, &str)]) -> String {
        let mut all = Pieces::default();
        pieces.iter().for_each(|(number, kind, text)| all.set(number - 1, *kind == 'd', text));
        all.join()
    }

    #[test]
    fn names_of_parameters() {
        for (name, piece, is_implied, param) in
            [("born_on", 0, false, "born_on(1i)"), ("event[starts_at]", 5, true, "event[starts_at(6d)]")]
        {
            assert_eq!(Pieces::param(name, piece, is_implied), param);
        }
        assert_eq!(Pieces::of_param("born_on(1i)"), Some(("born_on", 0, false)));
        assert_eq!(Pieces::of_param("f(x)(6d)"), Some(("f(x)", 5, true)));
        for other in ["born_on", "born_on(0i)", "born_on(7i)", "born_on(1)", "born_on(i)", "(1i)", "born_on(1i", "born_on(-1i)", "ı(ıi)"]
        {
            assert_eq!(Pieces::of_param(other), None, "{other}");
        }
    }

    #[test]
    fn dates_and_times() {
        assert_eq!(join(&[(1, 'i', "2026"), (2, 'i', "2"), (3, 'i', " 9 ")]), "2026-02-09");
        assert_eq!(join(&[(4, 'i', "9"), (5, 'i', "05")]), "09:05");
        let all = [(1, 'i', "2026"), (2, 'i', "12"), (3, 'i', "29"), (4, 'i', "10"), (5, 'i', "30"), (6, 'i', "0")];
        assert_eq!(join(&all), "2026-12-29T10:30:00");
        assert_eq!(Pieces::split("2026-12-29T10:30:00"), [2026, 12, 29, 10, 30, 0].map(Some));

        // Of a month, the day goes without saying. Of a time, the date does.
        assert_eq!(join(&[(1, 'i', "2026"), (2, 'i', "12"), (3, 'd', "1")]), "2026-12-01");
        assert_eq!(join(&[(1, 'i', ""), (2, 'i', ""), (3, 'd', "1")]), "");
        let date = [(1, 'd', "2026"), (2, 'd', "12"), (3, 'd', "29")];
        assert_eq!(join(&[&date[..], &[(4, 'i', "10"), (5, 'i', "30")]].concat()), "2026-12-29T10:30");
        assert_eq!(join(&[&date[..], &[(4, 'i', ""), (5, 'i', "")]].concat()), "");
        assert_eq!(join(&date), "");

        // What is missing is still so when the form comes back.
        let some = [(1, 'i', "2026"), (2, 'i', ""), (3, 'i', "29"), (4, 'i', ""), (5, 'i', "")];
        assert_eq!((join(&some[..3]), join(&some)), ("2026--29".to_string(), "2026--29T:".to_string()));
        assert_eq!(Pieces::split("2026--29T:"), [Some(2026), None, Some(29), None, None, None]);
        assert_eq!(Pieces::split("--T10:30")[2..5], [None, Some(10), Some(30)]);
        assert_eq!(Pieces::split("10:30"), [None, None, None, Some(10), Some(30), None]);
        assert_eq!(Pieces::split("whenever"), [None; 6]);
    }
}
