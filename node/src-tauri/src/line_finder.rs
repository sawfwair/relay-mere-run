//! Finds each line of a script in one recording of all of them. The words come
//! from the script and their times from a transcript, which hears some of them
//! wrong; the cuts go into the pauses between lines.

use crate::pcm::Sound;

/// Words a transcriber heard together, and when.
#[derive(Debug, Clone)]
pub struct Heard {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

/// Where a line is, in samples. None when it could not be made out.
pub type Found = Option<(usize, usize)>;

/// Sound kept before a line's first word and after its last.
const LEAD_SECONDS: f64 = 0.05;
const TAIL_SECONDS: f64 = 0.12;
const SHORTEST_LINE_SECONDS: f64 = 0.15;
/// A gap this long is a pause, not the space between two words.
const PAUSE_SECONDS: f64 = 0.12;
/// Quieter than this part of the loudest speech counts as a pause.
const QUIET: f64 = 0.045;
/// A line needs this much of its words to be heard.
const ENOUGH: f64 = 0.5;
/// With this much of them, speech in the right place is still taken for it.
const A_LITTLE: f64 = 0.3;
/// "Mm." or a lone name is often heard wrong or not at all, so for so few words
/// it is enough that something about this long is said where the line belongs.
const FEW_WORDS: usize = 2;
const FEW_WORDS_SECONDS: f64 = 5.0;
/// From this many lines on, not hearing any of them says something about all.
const CONVERSATION: usize = 3;

#[derive(Debug)]
struct Word {
    text: String,
    /// The middle of the word, guessed from its place in what was heard together.
    at: f64,
}

/// What is said aloud: cues such as `[sighs]` and speaker tags are not.
pub fn words(text: &str) -> Vec<String> {
    let mut found = vec![String::new()];
    let (mut cue, mut tag) = (0usize, false);
    for letter in text.chars() {
        match letter {
            '[' => cue += 1,
            ']' => cue = cue.saturating_sub(1),
            '<' => tag = true,
            '>' => tag = false,
            _ if cue > 0 || tag => {}
            // Written without spaces, so each sign is a word.
            '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' => {
                found.push(letter.to_string());
                found.push(String::new());
            }
            '\'' | '’' => {}
            _ if letter.is_alphanumeric() => {
                let last = found.len() - 1;
                found[last].extend(letter.to_lowercase());
            }
            _ => found.push(String::new()),
        }
    }
    found.retain(|word| !word.is_empty());
    found
}

fn timed(heard: &[Heard]) -> Vec<Word> {
    let mut all = Vec::new();
    for part in heard {
        let said = words(&part.text);
        let letters: usize = said.iter().map(|word| word.chars().count() + 1).sum();
        let pace = (part.end - part.start) / letters.max(1) as f64;
        let mut before = 0usize;
        for text in said {
            let count = text.chars().count() + 1;
            let at = part.start + pace * (before as f64 + count as f64 / 2.0);
            before += count;
            all.push(Word { text, at });
        }
    }
    all
}

/// How alike two words are: 2 the same, 1 nearly, -1 not.
fn alike(a: &str, b: &str) -> i32 {
    if a == b {
        return 2;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let changed = corner + usize::from(x != y);
            corner = row[j + 1];
            row[j + 1] = changed.min(corner + 1).min(row[j] + 1);
        }
    }
    if row[b.len()] * 5 <= a.len().max(b.len()) * 2 {
        1
    } else {
        -1
    }
}

/// For each word of the script, the heard word it matches, keeping their order.
fn matches(script: &[String], heard: &[Word]) -> Vec<Option<usize>> {
    let (rows, columns) = (script.len(), heard.len());
    let mut best = vec![vec![0i32; columns + 1]; rows + 1];
    for i in 1..=rows {
        best[i][0] = -(i as i32);
        for j in 1..=columns {
            best[0][j] = -(j as i32);
            best[i][j] = (best[i - 1][j - 1] + alike(&script[i - 1], &heard[j - 1].text))
                .max(best[i - 1][j] - 1)
                .max(best[i][j - 1] - 1);
        }
    }
    let mut found = vec![None; rows];
    let (mut i, mut j) = (rows, columns);
    while i > 0 && j > 0 {
        let score = alike(&script[i - 1], &heard[j - 1].text);
        if best[i][j] == best[i - 1][j - 1] + score {
            if score > 0 {
                found[i - 1] = Some(j - 1);
            }
            i -= 1;
            j -= 1;
        } else if best[i][j] == best[i - 1][j] - 1 {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    found
}

struct Quiet {
    levels: Vec<f64>,
    window: usize,
    limit: f64,
}

impl Quiet {
    fn of(sound: &Sound) -> Quiet {
        let (levels, window) = sound.loudness();
        let mut sorted = levels.clone();
        sorted.sort_by(f64::total_cmp);
        let loud = sorted.get(sorted.len() * 95 / 100).copied().unwrap_or(0.0);
        Quiet {
            levels,
            window,
            limit: (loud * QUIET).max(24.0),
        }
    }

    fn is_quiet(&self, window: usize) -> bool {
        self.levels
            .get(window)
            .is_none_or(|level| *level < self.limit)
    }

    /// Runs of quiet or of speech between two samples, in windows.
    fn runs(&self, from: usize, to: usize, quiet: bool) -> Vec<(usize, usize)> {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for window in from / self.window..to.div_ceil(self.window).min(self.levels.len()) {
            if self.is_quiet(window) != quiet {
                continue;
            }
            match runs.last_mut() {
                Some(run) if run.1 == window => run.1 += 1,
                _ => runs.push((window, window + 1)),
            }
        }
        runs
    }

    /// Where to cut between two samples: inside the longest pause, or at the quietest moment.
    fn cut(&self, from: usize, to: usize) -> usize {
        if let Some((start, end)) = self
            .runs(from, to, true)
            .into_iter()
            .max_by_key(|(start, end)| end - start)
        {
            return ((start + end) * self.window / 2).clamp(from, to.max(from));
        }
        let quietest = (from / self.window..to.div_ceil(self.window).min(self.levels.len()))
            .min_by(|a, b| self.levels[*a].total_cmp(&self.levels[*b]));
        quietest.map_or((from + to) / 2, |window| {
            (window * self.window + self.window / 2).clamp(from, to.max(from))
        })
    }

    /// The stretches of speech between two samples, with short gaps closed.
    fn speech(&self, from: usize, to: usize, pause: usize) -> Vec<(usize, usize)> {
        let mut parts: Vec<(usize, usize)> = Vec::new();
        for (start, end) in self.runs(from, to, false) {
            match parts.last_mut() {
                Some(part) if (start * self.window).saturating_sub(part.1) < pause => {
                    part.1 = end * self.window;
                }
                _ => parts.push((start * self.window, end * self.window)),
            }
        }
        parts
    }
}

/// What was heard of one line.
struct Span {
    words: usize,
    /// How many of its words were heard.
    heard: usize,
    /// The places of the first and last of them among everything that was heard.
    first: usize,
    last: usize,
    /// How many of its words come before the first of them, and after the last.
    head: usize,
    tail: usize,
    /// How many of its words are numbers in figures, which may be heard as words.
    figures: usize,
    /// Its words are in letters the transcriber does not know.
    foreign: bool,
}

impl Span {
    fn is_clear(&self) -> bool {
        self.heard > 0 && self.heard as f64 >= self.words as f64 * ENOUGH
    }

    /// Whether speech nobody made out can be this line. Something else entirely
    /// was said when hardly a word of it was heard, and it is better said again.
    /// `number` is whether figures were heard there: a number written out in the
    /// script may come back as those.
    fn may_be(&self, seconds: f64, number: bool) -> bool {
        if self.words - self.figures <= FEW_WORDS {
            return seconds <= FEW_WORDS_SECONDS;
        }
        self.foreign || number || self.heard as f64 >= self.words as f64 * A_LITTLE
    }
}

fn has_figures(word: &str) -> bool {
    word.chars().any(char::is_numeric)
}

/// The transcriber knows European languages. It cannot tell others apart, so
/// there the pauses are all there is to go by. Such a line can still have a
/// number or a borrowed word in it.
fn is_foreign(words: &[String]) -> bool {
    let unknown = words
        .iter()
        .filter(|word| word.chars().any(|letter| letter > '\u{52f}'));
    unknown.count() * 2 >= words.len()
}

/// Whether so little of a whole conversation was heard that the transcriber may
/// not know its language. A line or two can also just have been said wrong.
pub fn is_unheard(lines: &[String], heard: &[Heard]) -> bool {
    let spoken: Vec<Vec<String>> = lines.iter().map(|line| words(line)).collect();
    let spans = spans(&spoken, &timed(heard));
    let sum = |of: fn(&Span) -> usize| spans.iter().map(of).sum::<usize>() as f64;
    lines.len() >= CONVERSATION && sum(|span| span.heard) < sum(|span| span.words) * A_LITTLE
}

/// Which lines had enough of their own words heard to be sure of them.
pub fn plainly_heard(lines: &[String], heard: &[Heard]) -> Vec<bool> {
    let spoken: Vec<Vec<String>> = lines.iter().map(|line| words(line)).collect();
    let spans = spans(&spoken, &timed(heard));
    spans.iter().map(Span::is_clear).collect()
}

fn spans(lines: &[Vec<String>], heard: &[Word]) -> Vec<Span> {
    let script: Vec<String> = lines.iter().flatten().cloned().collect();
    let found = matches(&script, heard);
    let mut at = 0;
    lines
        .iter()
        .map(|line| {
            let place = &found[at..at + line.len()];
            at += line.len();
            let own: Vec<usize> = place.iter().flatten().copied().collect();
            let missing = |word: &&Option<usize>| word.is_none();
            Span {
                words: line.len(),
                heard: own.len(),
                first: own.first().copied().unwrap_or(0),
                last: own.last().copied().unwrap_or(0),
                head: place.iter().take_while(missing).count(),
                tail: place.iter().rev().take_while(missing).count(),
                figures: line.iter().filter(|word| has_figures(word)).count(),
                foreign: is_foreign(line),
            }
        })
        .collect()
}

/// Between which moments one line ends and the next begins. A word between them
/// that was heard wrong goes to the line that is missing one there.
fn border(line: &Span, next: &Span, heard: &[Word]) -> (f64, f64) {
    let (mut from, mut to) = (line.last, next.first);
    if from + 1 < to {
        match (line.tail > 0, next.head > 0) {
            (true, false) => from = to - 1,
            (false, true) => to = from + 1,
            _ => {}
        }
    }
    (heard[from].at, heard[to].at)
}

/// How many of the words heard around lines nobody made out belong to the end of
/// the line before them and to the beginning of the one after. Those lines may
/// have as many as the script gives them, unless they were hardly said at all.
fn strays(
    before: Option<&Span>,
    unclear: &[Span],
    after: Option<&Span>,
    heard: usize,
) -> (usize, usize) {
    let from = before.map_or(0, |line| line.last + 1);
    let said = after.map_or(heard, |line| line.first).saturating_sub(from);
    let written: usize = unclear.iter().map(|line| line.words).sum();
    let unsaid =
        unclear.iter().all(|line| line.heard == 0) && (said as f64) < written as f64 * A_LITTLE;
    let spare = if unsaid {
        said
    } else {
        said.saturating_sub(written)
    };
    let ending = before.map_or(0, |line| line.tail.min(spare));
    let opening = after.map_or(0, |line| line.head.min(spare - ending));
    (ending, opening)
}

/// Cuts one recording into its lines. A line nobody could make out is taken
/// from the speech left between its neighbours when that is plainly it.
pub fn find(sound: &Sound, lines: &[String], heard: &[Heard]) -> Vec<Found> {
    cut(sound, lines, heard, false)
}

/// The same for a language the transcriber does not know, where the pauses are
/// all there is to go by.
pub fn find_by_pauses(sound: &Sound, lines: &[String], heard: &[Heard]) -> Vec<Found> {
    cut(sound, lines, heard, true)
}

fn cut(sound: &Sound, lines: &[String], heard: &[Heard], unknown: bool) -> Vec<Found> {
    let quiet = Quiet::of(sound);
    let spoken: Vec<Vec<String>> = lines.iter().map(|line| words(line)).collect();
    let heard = timed(heard);
    let mut spans = spans(&spoken, &heard);
    spans.iter_mut().for_each(|span| span.foreign |= unknown);
    let mut found: Vec<Found> = vec![None; lines.len()];
    let seconds = |(start, end): (usize, usize)| (end - start) as f64 / f64::from(sound.rate);
    let taken = |line: usize, from: usize, to: usize| {
        let number = heard
            .iter()
            .any(|word| has_figures(&word.text) && (from..to).contains(&sound.at(word.at)));
        trimmed(&quiet, sound, from, to).filter(|place| spans[line].may_be(seconds(*place), number))
    };
    // The lines nobody made out from `line` on, and the clear ones around them.
    let around = |line: usize| {
        let unclear = spans[line..]
            .iter()
            .take_while(|span| !span.is_clear())
            .count();
        let before = line.checked_sub(1).map(|index| &spans[index]);
        let after = spans.get(line + unclear);
        let (ending, opening) = strays(before, &spans[line..line + unclear], after, heard.len());
        let ends = before.map_or(0, |span| sound.at(heard[span.last + ending].at));
        let opens = after.map(|span| sound.at(heard[span.first - opening].at));
        (unclear, ends, opens)
    };
    let (mut line, mut from) = (0, 0);
    while line < lines.len() {
        if spans[line].is_clear() {
            let to = match spans.get(line + 1) {
                Some(next) if next.is_clear() => {
                    let (end, start) = border(&spans[line], next, &heard);
                    quiet.cut(sound.at(end), sound.at(start))
                }
                // The next line is unclear, so this one ends at its first pause.
                Some(_) => {
                    let (_, ends, opens) = around(line + 1);
                    first_pause(&quiet, sound, ends, opens.unwrap_or(sound.samples.len()))
                }
                None => sound.samples.len(),
            };
            found[line] = trimmed(&quiet, sound, from, to);
            from = to;
            line += 1;
            continue;
        }
        let (unclear, _, opens) = around(line);
        let to = opens.map_or(sound.samples.len(), |opens| {
            last_pause(&quiet, sound, from, opens)
        });
        let parts = quiet.speech(from, to, sound.at(PAUSE_SECONDS * 2.0));
        if unclear == 1 && !parts.is_empty() {
            found[line] = taken(line, from, to);
        } else if parts.len() == unclear {
            for (index, (start, end)) in parts.into_iter().enumerate() {
                found[line + index] = taken(line + index, start, end.min(to));
            }
        }
        from = to;
        line += unclear;
    }
    found
}

fn first_pause(quiet: &Quiet, sound: &Sound, from: usize, to: usize) -> usize {
    let long = sound.at(PAUSE_SECONDS) / quiet.window;
    quiet
        .runs(from, to, true)
        .into_iter()
        .find(|(start, end)| end - start >= long)
        .map_or_else(
            || quiet.cut(from, to),
            |(start, end)| (start + end) * quiet.window / 2,
        )
}

fn last_pause(quiet: &Quiet, sound: &Sound, from: usize, to: usize) -> usize {
    let long = sound.at(PAUSE_SECONDS) / quiet.window;
    quiet
        .runs(from, to, true)
        .into_iter()
        .rfind(|(start, end)| end - start >= long)
        .map_or_else(
            || quiet.cut(from, to),
            |(start, end)| (start + end) * quiet.window / 2,
        )
}

/// Leaves out the silence around a line, all but a breath of it.
fn trimmed(quiet: &Quiet, sound: &Sound, from: usize, to: usize) -> Found {
    let speech = quiet.speech(from, to, 0);
    let (first, last) = (speech.first()?, speech.last()?);
    let start = first.0.saturating_sub(sound.at(LEAD_SECONDS)).max(from);
    let end = (last.1 + sound.at(TAIL_SECONDS)).min(to);
    (end > start && end - start >= sound.at(SHORTEST_LINE_SECONDS)).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speech as a tone and pauses as silence, each so many hundredths of a second.
    fn recording(parts: &[(bool, usize)]) -> Sound {
        let mut samples = Vec::new();
        for (speech, hundredths) in parts {
            samples.extend((0..hundredths * 10).map(|index| {
                if *speech {
                    if index % 2 == 0 {
                        9000
                    } else {
                        -9000
                    }
                } else {
                    0
                }
            }));
        }
        Sound {
            rate: 1000,
            samples,
        }
    }

    fn heard(text: &str, start: f64, end: f64) -> Heard {
        Heard {
            text: text.into(),
            start,
            end,
        }
    }

    fn lines(all: &[&str]) -> Vec<String> {
        all.iter().map(|line| (*line).to_string()).collect()
    }

    fn near(found: Found, start: f64, end: f64) {
        let (a, b) = found.expect("a line");
        let (a, b) = (a as f64 / 1000.0, b as f64 / 1000.0);
        assert!(
            (a - start).abs() < 0.08 && (b - end).abs() < 0.16,
            "{a}..{b} is not {start}..{end}"
        );
    }

    #[test]
    fn no_cut_is_past_the_end_of_the_recording() {
        // The last window of the recording is only a few samples, and the last line was not made out.
        let mut sound = recording(&[(true, 300)]);
        sound.samples.extend([0; 4]);
        let lines = ["We wait here.".to_string(), "Mumbled words.".to_string()];
        for (start, end) in find(&sound, &lines, &[heard("We wait here.", 0.0, 2.9)])
            .into_iter()
            .flatten()
        {
            assert!(start <= end && end <= sound.samples.len(), "{start} {end}");
        }
        let quiet = Quiet::of(&sound);
        for from in [0, 2_900, 3_000, 3_003] {
            let cut = quiet.cut(from, sound.samples.len());
            assert!((from..=sound.samples.len()).contains(&cut), "{from} {cut}");
        }
    }

    #[test]
    fn only_what_is_said_aloud_is_a_word() {
        assert_eq!(
            words("<|speaker:1|> [sighs] It's Mara\u{2019}s [low, tired] turn, 7 a.m."),
            ["its", "maras", "turn", "7", "a", "m"]
        );
        assert_eq!(words("\u{706f}\u{53f0}"), ["\u{706f}", "\u{53f0}"]);
        assert!(words("[laughs]").is_empty());
    }

    #[test]
    fn each_line_is_cut_in_the_pause_after_it() {
        let sound = recording(&[
            (true, 200),
            (false, 60),
            (true, 150),
            (false, 40),
            (true, 100),
        ]);
        let found = find(
            &sound,
            &lines(&[
                "You kept the light burning.",
                "Somebody had to.",
                "All night?",
            ]),
            &[
                heard("You kept the light burning.", 0.0, 2.0),
                heard("Somebody had to.", 2.6, 4.1),
                heard("All night?", 4.5, 5.5),
            ],
        );
        near(found[0], 0.0, 2.0);
        near(found[1], 2.6, 4.1);
        near(found[2], 4.5, 5.5);
    }

    #[test]
    fn two_lines_heard_as_one_are_still_told_apart() {
        let sound = recording(&[(true, 100), (false, 30), (true, 100)]);
        let found = find(
            &sound,
            &lines(&["Who is there?", "Only the wind."]),
            &[heard("Who is there only the wind", 0.0, 2.3)],
        );
        near(found[0], 0.0, 1.0);
        near(found[1], 1.3, 2.3);
    }

    #[test]
    fn a_name_heard_wrong_does_not_lose_its_line() {
        let sound = recording(&[(true, 100), (false, 30), (true, 100)]);
        let found = find(
            &sound,
            &lines(&["Good morning, Mara.", "Morning, Artur."]),
            &[
                heard("Good morning, Mora.", 0.0, 1.0),
                heard("Morning, Arthur.", 1.3, 2.3),
            ],
        );
        near(found[0], 0.0, 1.0);
        near(found[1], 1.3, 2.3);
    }

    #[test]
    fn a_word_nobody_made_out_is_the_speech_between_its_neighbours() {
        let sound = recording(&[
            (true, 100),
            (false, 30),
            (true, 40),
            (false, 30),
            (true, 100),
        ]);
        let found = find(
            &sound,
            &lines(&["Did you hear that?", "Mm.", "There it is again."]),
            &[
                heard("Did you hear that?", 0.0, 1.0),
                heard("There it is again.", 2.0, 3.0),
            ],
        );
        near(found[0], 0.0, 1.0);
        near(found[1], 1.3, 1.7);
        near(found[2], 2.0, 3.0);
    }

    #[test]
    fn something_else_said_in_its_place_is_not_the_line() {
        let sound = recording(&[(true, 200)]);
        let whole = |line: &str, said: &[Heard]| find(&sound, &lines(&[line]), said)[0];
        let astray = [heard("Thank you for watching everyone.", 0.0, 2.0)];
        assert!(whole("Come home before it gets dark.", &astray).is_none());
        assert!(whole("Come home before it gets dark.", &[]).is_none());
        // Half heard is still the line, and so is a lone name nobody could spell.
        let half = [heard("Come hoon befall it goes.", 0.0, 2.0)];
        near(whole("Come home before it gets dark.", &half), 0.0, 2.0);
        near(whole("Siobhan!", &[heard("Shavon.", 0.0, 2.0)]), 0.0, 2.0);
        assert_eq!(
            plainly_heard(&lines(&["Siobhan!"]), &[heard("Shavon.", 0.0, 2.0)]),
            [false]
        );
        // Letters the transcriber does not know: the pauses are what there is.
        for line in [
            "灯台の光",
            "7時に来てください",
            "OK、行こうか",
            "我们3点见面吧",
        ] {
            near(whole(line, &[]), 0.0, 2.0);
        }
        // A number can be written one way and heard another.
        near(
            whole("Nineteen forty-five.", &[heard("1945.", 0.0, 2.0)]),
            0.0,
            2.0,
        );
        near(
            whole("7:30 p.m.", &[heard("Seven thirty PM.", 0.0, 2.0)]),
            0.0,
            2.0,
        );
        let long = recording(&[(true, 900)]);
        assert!(find(&long, &lines(&["Siobhan!"]), &[])[0].is_none());
    }

    #[test]
    fn a_word_heard_wrong_stays_with_the_line_that_misses_it() {
        // The longer pause is before the name, inside the first line.
        let sound = recording(&[
            (true, 100),
            (false, 50),
            (true, 40),
            (false, 30),
            (true, 100),
        ]);
        let found = find(
            &sound,
            &lines(&["Did you hear that? Siobhan!", "There it is again."]),
            &[
                heard("Did you hear that?", 0.0, 1.0),
                heard("Shavon.", 1.5, 1.9),
                heard("There it is again.", 2.2, 3.2),
            ],
        );
        near(found[0], 0.0, 1.9);
        near(found[1], 2.2, 3.2);
        // And the other way round: the name opens the second line.
        let sound = recording(&[
            (true, 100),
            (false, 30),
            (true, 40),
            (false, 50),
            (true, 100),
        ]);
        let found = find(
            &sound,
            &lines(&["Did you hear that?", "Siobhan! There it is again."]),
            &[
                heard("Did you hear that?", 0.0, 1.0),
                heard("Shavon.", 1.3, 1.7),
                heard("There it is again.", 2.2, 3.2),
            ],
        );
        near(found[0], 0.0, 1.0);
        near(found[1], 1.3, 3.2);
    }

    #[test]
    fn a_name_heard_wrong_is_not_given_to_a_murmur_beside_it() {
        let sound = recording(&[
            (true, 100),
            (false, 30),
            (true, 40),
            (false, 30),
            (true, 40),
            (false, 30),
            (true, 100),
        ]);
        let all = [
            heard("Did you hear that?", 0.0, 1.0),
            heard("Shavon.", 1.3, 1.7),
            heard("Hm.", 2.0, 2.4),
            heard("There it is again.", 2.7, 3.7),
        ];
        let first = ["Did you hear that, Siobhan?", "Mm.", "There it is again."];
        let found = find(&sound, &lines(&first), &all);
        near(found[0], 0.0, 1.7);
        near(found[1], 2.0, 2.4);
        near(found[2], 2.7, 3.7);
        // And when the name opens the line after it.
        let all = [
            heard("Did you hear that?", 0.0, 1.0),
            heard("Hm.", 1.3, 1.7),
            heard("Shavon.", 2.0, 2.4),
            heard("There it is again.", 2.7, 3.7),
        ];
        let last = ["Did you hear that?", "Mm.", "Siobhan! There it is again."];
        let found = find(&sound, &lines(&last), &all);
        near(found[0], 0.0, 1.0);
        near(found[1], 1.3, 1.7);
        near(found[2], 2.0, 3.7);
    }

    #[test]
    fn a_line_never_said_does_not_take_a_name_with_it() {
        let sound = recording(&[
            (true, 100),
            (false, 30),
            (true, 40),
            (false, 30),
            (true, 100),
        ]);
        let found = find(
            &sound,
            &lines(&[
                "Did you hear that, Siobhan?",
                "I should have told you years ago.",
                "There it is again.",
            ]),
            &[
                heard("Did you hear that?", 0.0, 1.0),
                heard("Shavon.", 1.3, 1.7),
                heard("There it is again.", 2.0, 3.0),
            ],
        );
        near(found[0], 0.0, 1.7);
        assert!(found[1].is_none());
        near(found[2], 2.0, 3.0);
    }

    #[test]
    fn a_language_nobody_knows_is_cut_at_its_pauses_when_that_is_asked_for() {
        let sound = recording(&[
            (true, 100),
            (false, 30),
            (true, 100),
            (false, 30),
            (true, 100),
        ]);
        let said = [heard("Bosh evden goal mission.", 0.0, 3.6)];
        let script = lines(&[
            "Yarın sabah erkenden gelecek misin?",
            "Belki de hiç gelmem artık.",
            "Kapıyı yine de açık bırakırım.",
        ]);
        assert!(is_unheard(&script, &said));
        assert!(find(&sound, &script, &said).iter().all(Option::is_none));
        let found = find_by_pauses(&sound, &script, &said);
        near(found[0], 0.0, 1.0);
        near(found[1], 1.3, 2.3);
        near(found[2], 2.6, 3.6);
        // A line or two may just have been said wrong, and so may one of many.
        assert!(!is_unheard(&script[..2], &said));
        let one_lost = [
            heard("Who left the lamp burning?", 0.0, 1.0),
            heard("All night it burned.", 1.3, 2.3),
        ];
        let known = lines(&[
            "Who left the lamp burning?",
            "All night it burned.",
            "Somebody had to keep it.",
        ]);
        assert!(!is_unheard(&known, &one_lost));
    }

    #[test]
    fn a_line_that_was_never_said_is_missing() {
        let sound = recording(&[(true, 100), (false, 30), (true, 100)]);
        let found = find(
            &sound,
            &lines(&[
                "Did you hear that?",
                "I should have told you years ago.",
                "There it is again.",
            ]),
            &[
                heard("Did you hear that?", 0.0, 1.0),
                heard("There it is again.", 1.3, 2.3),
            ],
        );
        assert!(found[0].is_some() && found[1].is_none() && found[2].is_some());
        assert_eq!(
            find(&Sound::default(), &lines(&["Hello."]), &[]),
            vec![None]
        );
    }
}
