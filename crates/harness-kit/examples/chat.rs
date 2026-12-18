//! Run one live turn from the current directory. The CLI uses its own account.
//! cargo run -p harness-kit --example chat -- codex "Where are the tests?"
use std::{env, io::Write, process::ExitCode};

use harness_kit::{Agent, Client, Error, Event, Result, Status, Turn};

async fn stream(mut turn: Turn) -> Result<Status> {
    let mut out = std::io::stdout();
    let mut written = 0;
    loop {
        match turn.next_event().await {
            Ok(Some(event)) => {
                if let Event::TextDelta { text } = event.as_ref() {
                    out.write_all(text.as_bytes())?;
                    out.flush()?;
                    written += text.len();
                }
            }
            // A slow terminal can fall behind. Fetch the rest from the outcome.
            Ok(None) | Err(Error::Lagged(_)) => break,
            Err(error) => return Err(error),
        }
    }
    let outcome = turn.result().await?;
    writeln!(out, "{}", &outcome.text[written..])?;
    Ok(outcome.status)
}

async fn run(client: &Client, prompt: String) -> Result<Status> {
    let chat = client.session("example", ".")?;
    let turn = chat.prompt(prompt)?;
    let control = turn.control();
    let output = stream(turn);
    tokio::pin!(output);
    tokio::select! {
        result = &mut output => result,
        signal = tokio::signal::ctrl_c() => {
            signal?;
            control.cancel();
            output.await
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::result::Result<ExitCode, Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let agent = match args.next().as_deref() {
        Some("codex") => Agent::codex(),
        Some("claude") => Agent::claude_code(),
        Some("opencode") => Agent::opencode(),
        Some("gemini") => Agent::gemini(),
        Some("antigravity") => Agent::antigravity(),
        _ => return Err("expected one of codex, claude, opencode, gemini or antigravity".into()),
    };
    let prompt = args.next().ok_or("provide a quoted prompt")?;
    if args.next().is_some() {
        return Err("pass the prompt as a single quoted argument".into());
    }

    let client = Client::new(agent)?;
    let result = run(&client, prompt).await;
    let shutdown = client.close().await;
    let status = result?;
    shutdown?;
    Ok(match status {
        Status::Completed => ExitCode::SUCCESS,
        Status::Cancelled => ExitCode::from(130),
    })
}
