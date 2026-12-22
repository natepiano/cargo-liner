//! Check a Cargo workspace with the verification script.

mod call;
#[cfg(test)]
mod cargo_command;
mod cli;
mod constants;
mod settings;
mod verify_script;
mod workspace;

use std::process::ExitCode;

use call::Request;

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let words: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = words.iter().map(String::as_str).collect();
    let call = cli::parse(&args, workspace::open)?;
    if let Request::Help(topic) = call.request {
        println!("{}", topic.text());
        return Ok(());
    }
    Err(verify_script::replace(&settings::load()?, &words).into())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(constants::REFUSAL_STATUS)
        },
    }
}
