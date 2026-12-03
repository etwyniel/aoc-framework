use std::env::{self, current_exe};
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, Write, stderr, stdin};
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use crate::{Answer, Day, OutputType, Part};
use anyhow::{Context, bail};
use curl::easy::{Easy, List};
use jiff::Timestamp;
use jiff::civil::date;

const URL_BASE: &str = "https://adventofcode.com";
const USER_AGENT: &str = "user-agent: github.com/etwyniel/aoc-framework by etwyniel@gmail.com";

macro_rules! ansi_escape {
    ($seq:literal) => {
        concat!("\x1b[", $seq, "m")
    };
}

const ANSI_RESET: &str = ansi_escape!("0");

/// build curl client for adventofcode.com
fn get_client(session_key: &str) -> anyhow::Result<Easy> {
    let mut easy = Easy::new();
    easy.cookie(&format!("session={session_key}"))?;
    let mut list = List::new();
    list.append(USER_AGENT)?;
    easy.http_headers(list)?;
    Ok(easy)
}

pub struct Checker {
    inputs_dir: PathBuf,
    filters: Vec<i8>,
    session_key: Option<String>,
}

impl Checker {
    pub fn new(session_key: Option<String>, filter: &str) -> anyhow::Result<Self> {
        let inputs_dir = if let Ok(dir) = env::var("CARGO_MANIFEST_DIR") {
            // if run as `cargo run`, have inputs directory next to src directory
            PathBuf::from(dir)
        } else {
            // otherwise have input directory next to binary
            current_exe()?.parent().unwrap().to_owned()
        }
        .join("inputs");
        if !inputs_dir.is_dir() {
            std::fs::create_dir(&inputs_dir)?;
        }
        if session_key.is_none() {
            // warn but carry on
            eprintln!("Could not find AOC_TOKEN in env");
        }
        // setup filters
        // -1: skip
        // 0: run both parts
        // n: run part n only
        let default_filter = if filter.trim().is_empty() { 0 } else { -1 };
        let mut filters = vec![default_filter; 25];
        // parse comma-separated list of filters in the form <d>[.<p>]
        for flt in filter.split(',') {
            if flt.is_empty() {
                continue;
            }
            let mut it = flt.split('.').map(|s| s.parse::<i8>());

            let (day, part) = match (it.next(), it.next()) {
                // run specific part of that day
                (Some(day), Some(part)) => (day?, part?),
                // run both parts of that day
                (Some(day), None) => (day?, 0),
                // invalid, ignore
                _ => continue,
            };
            filters[day as usize - 1] = part;
        }
        Ok(Checker {
            inputs_dir,
            session_key,
            filters,
        })
    }

    /// build checker for the specified part
    pub fn for_part<D: Day, P: Part>(&self) -> PartChecker<'_> {
        PartChecker {
            c: self,
            y: D::YEAR,
            d: D::N,
            p: P::N,
            runner: |reader| P::run(reader),
            example: D::EXAMPLE,
            example2: D::PART2_EXAMPLE,
            example_result: P::EXAMPLE_RESULT,
            benchmark_runner: |reader| P::bench(reader),
            session_key: self.session_key.as_deref(),
        }
    }

    pub fn run_part<D: Day, P: Part>(&self) -> &Self {
        self.for_part::<D, P>().run_and_display();
        self
    }

    pub fn run<D: Day>(&self, #[allow(unused)] day: D) -> &Self {
        self.run_part::<D, D::Part1>().run_part::<D, D::Part2>()
    }

    pub fn run_day<D: Day>(&self) {
        self.run_part::<D, D::Part1>().run_part::<D, D::Part2>();
    }
}

pub struct PartChecker<'a> {
    c: &'a Checker,
    y: u16,
    d: u8,
    p: u8,
    runner: fn(&mut dyn BufRead) -> anyhow::Result<Answer>,
    example: Option<&'static str>,
    example2: Option<&'static str>,
    example_result: Option<Answer>,
    benchmark_runner: fn(&mut dyn BufRead) -> Option<Duration>,
    session_key: Option<&'a str>,
}

/// correct and incorrect answers
type Answers = (Option<String>, Vec<(OutputType, String)>);

impl<'a> PartChecker<'a> {
    /// Path to the answer file for this day.
    fn output_file(&self) -> PathBuf {
        self.c
            .inputs_dir
            .join(format!("{}-12-{}.out", self.y, self.d))
    }

    /// Path to the input file for this day.
    fn input_file(&self) -> PathBuf {
        self.c
            .inputs_dir
            .join(format!("{}-12-{}.in", self.y, self.d))
    }

    /// Write answer for this part to filesystem.
    fn save_answer(&self, answer: &str, ty: &OutputType) -> anyhow::Result<()> {
        self.save_answer_for_part(answer, ty, self.p)
    }

    /// Write answer for the specified part to filesystem.
    fn save_answer_for_part(&self, answer: &str, ty: &OutputType, part: u8) -> anyhow::Result<()> {
        let c = match ty {
            OutputType::Correct => '=',
            OutputType::TooLow => '<',
            OutputType::TooHigh => '>',
            OutputType::Invalid => '!',
            _ => return Ok(()), // not an answer we care to save
        };
        let mut f = File::options()
            .append(true)
            .create(true)
            .open(self.output_file())?;
        // append new answer to answer file
        writeln!(&mut f, "{}{c}{answer}", part)?;
        Ok(())
    }

    /// Read saved answers from filesystem.
    fn get_saved_answers(&self) -> anyhow::Result<Answers> {
        let f = BufReader::new(File::open(self.output_file())?);
        // parse answer file
        let p = self.p.to_string();
        let mut correct = None;
        let incorrect = f
            .lines()
            .map_while(Result::ok)
            .filter_map(|ln| {
                // filter out other part(s)
                let ln = ln.strip_prefix(&p)?;
                // split marker and answer
                let (c, answer) = ln.trim_start().split_at_checked(1)?;
                let answer = answer.trim().to_string();
                let ty = match c {
                    "=" => {
                        // set correct answer, return None to not add it to incorrect vector
                        correct = Some(answer);
                        return None;
                    }
                    ">" => OutputType::TooHigh,
                    "<" => OutputType::TooLow,
                    "!" => OutputType::Invalid,
                    _ => return None,
                };
                Some((ty, answer))
            })
            .collect();
        Ok((correct, incorrect))
    }

    #[allow(unused)]
    fn submit_answer(&self, res_str: &str) -> anyhow::Result<OutputType> {
        // retrieve http client to submit answer
        let Some(session_key) = self.session_key else {
            // no client (missing token), don't know if answer is correct
            return Ok(OutputType::Unknown);
        };

        let mut client = get_client(session_key)?;
        let y = self.y;
        let d = self.d;
        let p = self.p;
        let always_check = env::var("AOC_ALWAYS_CHECK")
            .map(|v| v != "0" && v != "false")
            .unwrap_or(false);
        if !always_check {
            // prompt user whether to submit answer
            eprintln!("{y}-12-{d}.{p} => {res_str}\nCheck answer? (yes/no): ",);
            stderr().flush()?;

            // read answer
            let mut line = String::new();
            stdin().read_line(&mut line)?;
            if line.trim().to_lowercase() != "yes" {
                return Ok(OutputType::Unknown);
            }
        }

        // submit answer to adventofcode.com
        let form = format!("level={}&answer={}", self.p, res_str);
        client.url(&format!("{URL_BASE}/{y}/day/{d}/answer"))?;
        client.post(true)?;
        client.post_field_size(form.len() as u64)?;
        client.read_function(move |buf| Ok(form.as_bytes().read(buf).unwrap_or(0)))?;

        let mut resp_body = Vec::new();
        {
            // read body to determine if answer was correct
            let mut transfer = client.transfer();
            transfer.write_function(|data| {
                resp_body.extend_from_slice(data);
                Ok(data.len())
            })?;

            transfer.perform()?;
        }
        let status = client.response_code()?;
        let resp = String::from_utf8(resp_body.clone())?;
        if !(200..300).contains(&status) {
            bail!("request failed with status {}: {}", status, resp)
        }
        let ty = if !resp.contains("not the right answer") {
            OutputType::Correct
        } else if resp.contains("too high") {
            OutputType::TooHigh
        } else if resp.contains("too low") {
            OutputType::TooLow
        } else {
            OutputType::Invalid
        };
        Ok(ty)
    }

    /// Fetch day page on adventofcode.com with token,
    /// and extract and return answer reminders.
    fn fetch_submitted_answers(&self) -> anyhow::Result<Vec<String>> {
        let Some(session_key) = self.session_key else {
            // no client (missing token)
            return Ok(Vec::new());
        };

        let mut client = get_client(session_key)?;
        client.url(&format!("{URL_BASE}/{}/day/{}", self.y, self.d))?;

        let mut resp_body = Vec::new();
        {
            let mut transfer = client.transfer();
            transfer.write_function(|data| {
                resp_body.extend_from_slice(data);
                Ok(data.len())
            })?;

            transfer.perform()?;
        }

        let resp = String::from_utf8(resp_body.clone())?;
        let mut body = resp.as_str();

        // extract answers from html
        let mut answers = Vec::with_capacity(2);
        while let Some(ndx) = body.find("Your puzzle answer was") {
            body = &body[ndx..];
            // find end of opening <code> tag
            let Some(start) = body.find('>') else {
                break;
            };
            body = &body[(start + 1)..];
            // find start of closing </code> tag
            let Some(end) = body.find('<') else { break };
            let answer = body[..end].trim().to_string();
            // advance slice
            body = &body[end..];

            self.save_answer_for_part(
                &answer,
                &OutputType::Correct,
                (answers.len() + 1).min(2) as u8,
            )?;
            answers.push(answer);
        }
        if answers.is_empty() {
            // no answers found in body, create empty outputs file to avoid fetching repeatedly
            File::create(self.output_file())?;
        }
        Ok(answers)
    }

    pub fn compare_answer_with_saved(
        &self,
        res: &Answer,
        (correct, incorrect): &Answers,
    ) -> OutputType {
        if res == &Answer::Num(0) || res == &Answer::Str("".into()) {
            // consider 0 and empty string invalid
            return OutputType::Invalid;
        }

        let res_str = res.to_string();
        if correct.as_deref() == Some(&res_str) {
            return OutputType::Correct;
        }

        if let Some((ty, _)) = incorrect.iter().find(|(_, prev)| prev == &res_str) {
            // previously attempted incorrect answer
            return ty.clone();
        }

        // compare numeric answers with previous too low / too high answers
        if let Answer::Num(n) = &res
            && let Some((ty, _)) = incorrect.iter().find(|(ty, v)| {
                let Ok(v) = v.parse::<u64>() else {
                    return false;
                };
                ty == &OutputType::TooLow && *n < v || ty == &OutputType::TooHigh && *n > v
            })
        {
            return ty.clone();
        }

        if let Some(correct) = correct {
            // result is not one of the previous incorrect answers, and not the correct answer
            return OutputType::Incorrect(correct.to_string());
        }
        OutputType::Unknown
    }

    /// Check computed answer, first against potential saved answers on filesystem,
    /// then by prompting the user via CLI to submit the answer and report on correctness.
    pub fn check_answer(&self, res: &Answer) -> anyhow::Result<OutputType> {
        let answers = match self.get_saved_answers() {
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .map(|e| e.kind() == ErrorKind::NotFound)
                    .unwrap_or(false) =>
            {
                // no outputs file found, fetch potential existing answers
                let answers = self.fetch_submitted_answers()?;
                // use fetched answer for this part
                (answers.into_iter().nth(self.p as usize - 1), Vec::new())
            }
            Err(e) => return Err(e),
            Ok(output) => output,
        };

        match self.compare_answer_with_saved(res, &answers) {
            OutputType::Unknown => (), // unknown answer, check it
            ty => return Ok(ty),
        }

        if atty::isnt(atty::Stream::Stdout) {
            // can't prompt user, answer correctness is unknown
            return Ok(OutputType::Unknown);
        }

        // prompt user on answer correctness
        eprintln!(
            "\x1b[38;5;8m???{ANSI_RESET} {}-12-{:02}.{} => {res}",
            self.y, self.d, self.p
        );
        eprint!("\tCorrect answer? [yes (y)/no (n)/too low (l)/too high (h)] ");
        stderr().flush()?;

        // read answer
        let mut line = String::new();
        stdin().read_line(&mut line)?;
        // clear prompt
        eprint!("\x1b[2A\x1b[J");
        // determine answer type from input
        let ty = match line.trim().to_lowercase().as_str() {
            "y" | "yes" => OutputType::Correct,
            "n" | "no" => OutputType::Invalid,
            "l" | "low" | "too low" => OutputType::TooLow,
            "h" | "high" | "too high" => OutputType::TooHigh,
            // return immediately, don't save unknown answers
            _ => return Ok(OutputType::Unknown),
        };

        if let Answer::Num(n) = res {
            let (_, incorrect) = answers;
            // numeric answer, check if ordering is coherent with saved answers
            if ty == OutputType::TooLow {
                if let Some((_, lower)) = incorrect.iter().find(|(ty, v)| {
                    ty == &OutputType::TooHigh && v.parse::<u64>().map(|v| v <= *n).unwrap_or(false)
                }) {
                    bail!("Conflicting answers:\n\t{n} is too low, but\n\t{lower} was too high")
                }
            } else if ty == OutputType::TooHigh
                && let Some((_, higher)) = incorrect.iter().find(|(ty, v)| {
                    ty == &OutputType::TooLow && v.parse::<u64>().map(|v| v >= *n).unwrap_or(false)
                })
            {
                bail!("Conflicting answers:\n\t{n} is too high, but\n\t{higher} was too low")
            }
        }

        // save answer, log potential error but continue
        if let Err(e) = self
            .save_answer(&res.to_string(), &ty)
            .context("failed to save answer {res_str}")
        {
            eprintln!("{e}");
            e.chain()
                .skip(1)
                .for_each(|cause| eprintln!("because: {}", cause));
        }
        Ok(ty)
    }

    /// Check input against example result.
    fn check(&self, input: &str) -> anyhow::Result<()> {
        let Some(expected) = &self.example_result else {
            println!("No example");
            return Ok(());
        };
        let input = &mut BufReader::new(input.trim_matches('\n').as_bytes());
        let result = (self.runner)(input).context("Failed to run on example")?;
        if &result != expected {
            bail!("Incorrect example result\n\tGot     \t{result}\n\tExpected\t{expected}",);
        }
        Ok(())
    }

    fn bench(&self, filename: &Path) -> Duration {
        let mut reader = BufReader::new(File::open(filename).unwrap());
        if let Some(d) = (self.benchmark_runner)(&mut reader) {
            return d;
        }
        let count = 100;
        let start = std::time::Instant::now();
        for _ in 0..count {
            reader.seek(std::io::SeekFrom::Start(0)).unwrap();
            (self.runner)(&mut reader).unwrap();
        }
        let delta = start.elapsed();
        delta / count
    }

    /// Fetch input file for the specified day from adventofcode.com.
    fn fetch_input_file(&self) -> anyhow::Result<()> {
        let Some(session_key) = self.session_key else {
            // no client (missing token)
            bail!("Missing AOC_TOKEN environment variable, cannot fetch input");
        };

        // check if puzzle input is available before downloading
        let puzzle_open = date(self.y as i16, 12, self.d as i8).in_tz("America/New_York")?;
        if Timestamp::now() < puzzle_open.into() {
            bail!("Puzzle input not yet available")
        }

        // perform fetch
        let mut resp_body = Vec::new();
        let mut client = get_client(session_key)?;
        client.url(&format!("{URL_BASE}/{}/day/{}/input", self.y, self.d))?;
        {
            let mut transfer = client.transfer();
            transfer.write_function(|data| {
                resp_body.extend_from_slice(data);
                Ok(data.len())
            })?;
            transfer.perform()?;
        }

        let status = client.response_code()?;
        if !(200..300).contains(&status) {
            // add response body to error
            bail!(
                "failed to get input with status {status}: {}",
                String::from_utf8(resp_body.clone())
                    .unwrap_or_else(|_| "failed to parse body".to_string())
            );
        }

        // save input on filesystem
        let input_file = self.input_file();
        let mut output = File::create(&input_file)?;
        output.write_all(&resp_body)?;
        Ok(())
    }

    /// Run this part. If an example input and an example result are present,
    /// the part is run on the example first, and an error is returned if the
    /// result does not match.
    pub fn run(&self) -> anyhow::Result<(Answer, OutputType, Duration)> {
        // Check example inputs/outputs
        let example = (self.p == 2)
            .then_some(self.example2)
            .flatten()
            .or(self.example);
        if let Some(example) = example {
            self.check(example)?;
        }
        // check input file exists on filesystem, download it if not
        let input_file = self.input_file();
        if !input_file.is_file() {
            self.fetch_input_file()?;
        }

        // run part on input file
        let mut reader = BufReader::new(File::open(&input_file)?);
        let start = std::time::Instant::now();
        let res = (self.runner)(&mut reader)?;
        let mut delta = start.elapsed();

        // check answer, run benchmark if correct and fast
        let ty = self.check_answer(&res)?;
        if ty == OutputType::Correct && delta < Duration::from_millis(1) {
            delta = self.bench(&input_file)
        }
        Ok((res, ty, delta))
    }

    pub fn run_and_display(&self) {
        const FG_RED: &str = ansi_escape!("1;31");
        const FG_GREEN: &str = ansi_escape!("1;32");
        const FG_YELLOW: &str = ansi_escape!("1;33");

        // check if part is filtered out
        let flt = self.c.filters[self.d as usize - 1];
        if flt != 0 && flt != self.p as i8 {
            return;
        }

        let id = format!("{}-12-{:02}.{}", self.y, self.d, self.p);
        let (res, ty, delta) = match self.run() {
            Ok(res) => res,
            Err(err) => {
                eprintln!("{FG_RED}ERR{ANSI_RESET} {id} => {err:?}");
                return;
            }
        };
        let mut status = "OK";
        let mut color = FG_GREEN;
        let mut msg = format!("{res:<15}");
        match ty {
            OutputType::Correct => (),
            OutputType::Incorrect(correct) => {
                status = "ERR";
                color = FG_RED;
                msg = format!("invalid result:\n\tGot:      {res}\n\tExpected: {correct}");
            }
            OutputType::TooHigh | OutputType::TooLow | OutputType::Invalid => {
                status = "ERR";
                color = FG_RED;
                let detail = if ty == OutputType::TooHigh {
                    " (too high)"
                } else if ty == OutputType::TooLow {
                    " (too low)"
                } else {
                    ""
                };
                msg = format!("{res:<15}\n\tinvalid result{detail}");
            }
            OutputType::Unknown => {
                status = "UNK";
                color = FG_YELLOW;
            }
        }
        eprintln!("{color}{status:<3}{ANSI_RESET} {id} =( {delta:^7.1?} )=> {msg}",)
    }
}
