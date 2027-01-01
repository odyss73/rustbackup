//! Plain text questions. Windows PE has no graphics driver to draw a window with, and
//! reading answers from standard input lets the tests drive the real program.

use crate::os;
use anyhow::{Context, Result};
use std::io::{BufRead, Write};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Standard input ended, so nobody can answer any more.
#[derive(Debug)]
pub struct Closed;
impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("There is no more input.")
    }
}
impl std::error::Error for Closed {}

fn line() -> Result<String> {
    let mut s = String::new();
    if std::io::stdin().lock().read_line(&mut s).context("Reading the keyboard")? == 0 {
        return Err(Closed.into());
    }
    Ok(s.trim_end_matches(['\r', '\n']).to_string())
}

pub fn title(t: &str) {
    println!("\n=== {t} ===\n");
}

pub fn ask(prompt: &str) -> Result<String> {
    print!("{prompt}: ");
    std::io::stdout().flush()?;
    Ok(line()?.trim().to_string())
}

/// Spaces are kept, since they can be part of a password.
pub fn ask_hidden(prompt: &str, show: bool) -> Result<String> {
    print!("{prompt}{}: ", if show { "" } else { " (nothing is shown while you type)" });
    std::io::stdout().flush()?;
    let _echo = (!show).then(os::hide_typing);
    let r = line();
    if !show {
        println!();
    }
    r
}

pub fn yes(prompt: &str, default: bool) -> Result<bool> {
    loop {
        let a = ask(&format!("{prompt} [{}]", if default { "Y/n" } else { "y/N" }))?;
        match a.to_ascii_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => println!("Type y or n."),
        }
    }
}

/// A number from 1 to `n`. Enter picks `default`, where there is one.
pub fn choose(prompt: &str, n: usize, default: Option<usize>) -> Result<usize> {
    let hint = default.map(|d| format!(", Enter = {d}")).unwrap_or_default();
    loop {
        let a = ask(&format!("{prompt} (1-{n}{hint})"))?;
        if let (true, Some(d)) = (a.is_empty(), default) {
            return Ok(d - 1);
        }
        match a.parse::<usize>() {
            Ok(i) if (1..=n).contains(&i) => return Ok(i - 1),
            _ => println!("Type a number from the list."),
        }
    }
}

/// Rewrites one line every second while `work` runs, so that a quiet step does not look stuck.
pub fn watch<T>(line: impl Fn(Duration) -> String + Send, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    std::thread::scope(|s| {
        let (tx, rx) = channel::<()>();
        s.spawn(move || {
            while rx.recv_timeout(Duration::from_secs(1)) == Err(RecvTimeoutError::Timeout) {
                progress(&line(start.elapsed()));
            }
            // Only if there was a line to end
            if start.elapsed() >= Duration::from_secs(1) {
                println!();
            }
        });
        let r = work();
        drop(tx);
        r
    })
}

/// `watch` for work that says nothing about how far it is.
pub fn busy<T>(text: &str, work: impl FnOnce() -> T) -> T {
    println!("{text} ...");
    watch(|t| format!("  still working, {}", clock(t)), work)
}

pub fn clock(t: Duration) -> String {
    let s = t.as_secs();
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    }
}

/// Rewrites one line on the screen.
pub fn progress(text: &str) {
    print!("\r{text:<78}");
    let _ = std::io::stdout().flush();
}

pub fn size(b: u64) -> String {
    match b {
        1_000_000_000_000.. => format!("{:.2} TB", b as f64 / 1e12),
        1_000_000_000.. => format!("{:.0} GB", b as f64 / 1e9),
        _ => format!("{:.0} MB", b as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watching_ends_with_the_work_and_keeps_its_result() {
        let start = Instant::now();
        assert_eq!(busy("Test", || 7), 7);
        assert!(start.elapsed() < Duration::from_millis(900), "a short step does not wait for the clock");
        assert_eq!(clock(Duration::from_secs(59)), "0:59");
        assert_eq!(clock(Duration::from_secs(3_725)), "1:02:05");
    }
}
