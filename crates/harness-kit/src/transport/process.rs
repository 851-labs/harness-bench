use std::{process::Stdio, sync::Arc, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{OwnedSemaphorePermit, mpsc, watch},
    time::timeout,
};

use super::router::{Outgoing, Router};
use crate::{Error, Result, error::protocol};

// The worker owns its process group on Unix. Kill before reaping the leader
// so a recycled PID can never target another application's group.
struct Guard(Child);

impl Guard {
    fn terminate(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self
            .0
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .filter(|id| *id > 1)
        {
            // SAFETY: process_group(0) makes the unreaped child its own group leader.
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
        let _ = self.0.start_kill();
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.terminate();
    }
}

pub(super) fn launch(
    cmd: &mut Command,
    router: Arc<Router>,
    rx: mpsc::Receiver<Outgoing>,
    mut closing: watch::Receiver<bool>,
    finished: watch::Sender<bool>,
    grace: Duration,
    permit: OwnedSemaphorePermit,
) -> Result<u32> {
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = Guard(
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| {
                Error::Transport(format!(
                    "launching {}: {err}",
                    cmd.as_std().get_program().to_string_lossy()
                ))
            })?,
    );
    let pid = child.0.id().ok_or(Error::Closed)?;
    let mut stdin = child.0.stdin.take().ok_or(Error::Closed)?;
    let mut stdout = BufReader::new(child.0.stdout.take().ok_or(Error::Closed)?);
    tokio::spawn(async move {
        let error = tokio::select! {
            biased;
            _ = closing.changed() => Error::Closed,
            error = read_loop(&mut stdout, &router) => error,
            error = write_loop(&mut stdin, rx, grace) => error,
            error = agent_exited(pid) => error,
        };
        router.fail(error);
        drop(stdin);
        if matches!(router.failure(), Some(Error::Closed)) {
            // Let native clients flush their stores. Bound cleanup even when a
            // descendant holds the pipe open or the agent ignores EOF.
            let _ = timeout(grace, tokio::io::copy(&mut stdout, &mut tokio::io::sink())).await;
        }
        child.terminate();
        let _ = timeout(grace, child.0.wait()).await;
        drop(permit);
        finished.send_replace(true);
    });
    Ok(pid)
}

// A tool can outlive its agent with a copy of the stdout pipe. Observe the
// group leader independently of EOF. Waiting without reaping leaves its PID
// reserved until Guard has signalled the process group.
#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn agent_exited(pid: u32) -> Error {
    use tokio::signal::unix::{SignalKind, signal};

    let mut children = match signal(SignalKind::child()) {
        Ok(signal) => signal,
        Err(e) => return e.into(),
    };
    loop {
        {
            // SAFETY: waitid receives writable, appropriately aligned storage.
            // Zero initialization covers WNOHANG with no outstanding exit status.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if rc == -1 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return error.into();
            }
            // SAFETY: this is a SIGCHLD record populated by waitid or all zeros.
            if unsafe { info.si_pid() } != 0 {
                return Error::Transport("agent process exited".into());
            }
        }
        if children.recv().await.is_none() {
            return Error::Closed;
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn agent_exited(_pid: u32) -> Error {
    std::future::pending().await
}

async fn write_loop(
    input: &mut ChildStdin,
    mut rx: mpsc::Receiver<Outgoing>,
    deadline: Duration,
) -> Error {
    while let Some(frame) = rx.recv().await {
        match timeout(deadline, input.write_all(&frame.bytes)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return e.into(),
            Err(_) => return Error::Timeout("writing to the agent"),
        }
    }
    Error::Closed
}

async fn read_loop<R: AsyncRead + Unpin>(input: &mut BufReader<R>, router: &Router) -> Error {
    let mut line = Vec::new();
    let mut burst = 0;
    loop {
        line.clear();
        match input
            .take(router.max_frame as u64)
            .read_until(b'\n', &mut line)
            .await
        {
            Ok(0) => return Error::Transport("agent closed stdout".into()),
            Ok(n) if !line.ends_with(b"\n") => {
                return if n >= router.max_frame {
                    Error::Limit("incoming frame")
                } else {
                    protocol("incomplete frame")
                };
            }
            Ok(n) => {
                let value = match serde_json::from_slice(&line) {
                    Ok(v) => v,
                    Err(e) => return e.into(),
                };
                if let Err(e) = router.deliver(value, n) {
                    return e;
                }
                // A buffered pipe can be continuously readable. Give the
                // writer, cancellation and session drivers time to run.
                burst += 1;
                if burst == 16 {
                    burst = 0;
                    tokio::task::yield_now().await;
                }
            }
            Err(e) => return e.into(),
        }
    }
}
