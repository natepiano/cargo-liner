mod tests;

use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::io::{self};

use crate::constants::CARGO_FINISHED;
use crate::constants::SANDBOX_FAULT;

#[derive(PartialEq, Eq)]
enum FrameState {
    Text,
    CarriageReturn,
}

fn lines(input: impl Read, mut emit: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut frame = Vec::new();
    let mut state = FrameState::Text;
    for byte in BufReader::new(input).bytes() {
        let byte = byte?;
        if byte == b'\n' {
            emit(&frame)?;
            frame.clear();
            state = FrameState::Text;
            continue;
        }
        if state == FrameState::CarriageReturn {
            frame.clear();
        }
        state = if byte == b'\r' {
            FrameState::CarriageReturn
        } else {
            frame.push(byte);
            FrameState::Text
        };
    }
    if state == FrameState::CarriageReturn || !frame.is_empty() {
        emit(&frame)?;
    }
    Ok(())
}

pub(super) fn without_progress_frames(input: impl Read, mut output: impl Write) -> io::Result<()> {
    lines(input, |line| {
        output.write_all(line)?;
        output.write_all(b"\n")
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SandboxFault {
    Found,
    Absent,
}

pub(super) fn sandbox_fault(input: impl Read) -> io::Result<SandboxFault> {
    let mut matched = 0;
    for byte in BufReader::new(input).bytes() {
        let byte = byte?;
        if byte == SANDBOX_FAULT[matched] {
            matched += 1;
            if matched == SANDBOX_FAULT.len() {
                return Ok(SandboxFault::Found);
            }
        } else {
            // Only the first byte of the signature is a lowercase s.
            matched = usize::from(byte == SANDBOX_FAULT[0]);
        }
    }
    Ok(SandboxFault::Absent)
}

#[derive(Default)]
struct Seconds {
    whole:    u64,
    fraction: Vec<u8>,
}
impl Seconds {
    fn add(&mut self, whole: u64, digits: &[u8]) {
        self.whole = self.whole.saturating_add(whole);
        if digits.len() > self.fraction.len() {
            self.fraction.resize(digits.len(), 0);
        }
        let mut carry = 0;
        for (place, digit) in self.fraction.iter_mut().zip(digits).rev() {
            let sum = *place + (digit - b'0') + carry;
            *place = sum % 10;
            carry = sum / 10;
        }
        self.whole = self.whole.saturating_add(u64::from(carry));
    }

    fn line(&mut self, line: &[u8]) {
        let Some(start) = line
            .windows(CARGO_FINISHED.len())
            .position(|part| part == CARGO_FINISHED)
        else {
            return;
        };
        let rest = &line[start + CARGO_FINISHED.len()..];
        for (index, part) in rest.windows(4).enumerate().rev() {
            if part == b" in "
                && let CargoDuration::Elapsed { whole, fraction } = duration(&rest[index + 4..])
            {
                self.add(whole, fraction);
                break;
            }
        }
    }
}

enum CargoDuration<'a> {
    Elapsed { whole: u64, fraction: &'a [u8] },
    Absent,
}

fn duration(text: &[u8]) -> CargoDuration<'_> {
    let mut rest = text;
    let mut minutes = 0;
    if let Some((value, after)) = number(rest)
        && let Some(seconds) = after.strip_prefix(b"m ")
    {
        minutes = value;
        rest = seconds;
    }
    let Some((seconds, after)) = number(rest) else {
        return CargoDuration::Absent;
    };
    let fraction = if let Some(decimal) = after.strip_prefix(b".") {
        let count = decimal.iter().take_while(|b| b.is_ascii_digit()).count();
        if count == 0 || decimal.get(count) != Some(&b's') {
            return CargoDuration::Absent;
        }
        &decimal[..count]
    } else if after.starts_with(b"s") {
        &[][..]
    } else {
        return CargoDuration::Absent;
    };
    CargoDuration::Elapsed {
        whole: minutes.saturating_mul(60).saturating_add(seconds),
        fraction,
    }
}

fn number(text: &[u8]) -> Option<(u64, &[u8])> {
    let len = text.iter().take_while(|b| b.is_ascii_digit()).count();
    let (digits, after) = text.split_at(len);
    let value = std::str::from_utf8(digits).ok()?.parse().ok()?;
    Some((value, after))
}

pub(super) fn build_seconds(input: impl Read) -> io::Result<u64> {
    let mut total = Seconds::default();
    lines(input, |line| {
        total.line(line);
        Ok(())
    })?;
    Ok(total.whole)
}
