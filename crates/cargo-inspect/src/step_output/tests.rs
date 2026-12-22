use std::io;
use std::io::Read;

use super::SandboxFault;
use super::build_seconds;
use super::sandbox_fault;
use super::without_progress_frames;

#[test]
fn progress_frames() -> io::Result<()> {
    for (input, expected) in [
        (&b""[..], &b""[..]),
        (b"one\ntwo", b"one\ntwo\n"),
        (b"first\r\n\nlast\r", b"first\n\nlast\n"),
        (b"one\rtwo\rthree\r\nfour\r\r\n", b"three\n\n"),
        (b"\xff\r\xfe\n\x80", b"\xfe\n\x80\n"),
    ] {
        for split in 0..=input.len() {
            let (first, last) = input.split_at(split);
            let mut output = Vec::new();
            without_progress_frames(first.chain(last), &mut output)?;
            assert_eq!(output, expected, "{input:?} split at {split}");
        }
    }
    Ok(())
}

#[test]
fn full_writer() {
    let mut output = [0; 3];
    assert!(
        matches!(without_progress_frames(&b"one"[..], &mut output[..]),Err(error) if error.kind()==io::ErrorKind::WriteZero)
    );
}

#[test]
fn sandbox_signature() -> io::Result<()> {
    let log = b"\xff error: sandbox_apply: Operation not permitted\n";
    for split in 0..=log.len() {
        let (first, last) = log.split_at(split);
        assert_eq!(
            sandbox_fault(first.chain(last))?,
            SandboxFault::Found,
            "split at {split}"
        );
    }
    assert_eq!(
        sandbox_fault(&b"sandbox_apply: Operation\nnot permitted\n"[..])?,
        SandboxFault::Absent
    );
    Ok(())
}

#[test]
fn cargo_seconds() -> io::Result<()> {
    let frames = "Finished dev in 90s\r".repeat(4096);
    let visible = format!("{frames}Finished test in 4.01s\n");
    let hidden = format!("{frames}ready\n");
    for (log, seconds) in [
        (visible.as_str(), 4),
        (hidden.as_str(), 0),
        ("    Finished dev in 0.23s\n", 0),
        ("Finished release in 1m 23s", 83),
        ("   Finished dev in 0.23s\n   Finished test in 1.77s\n", 2),
        ("   Finished dev in 1m 1.9s\nFinished test in 2m 3.2s", 185),
        ("test result: ok. finished in 3.21s\n", 0),
    ] {
        assert_eq!(build_seconds(log.as_bytes())?, seconds, "{log}");
    }
    Ok(())
}
