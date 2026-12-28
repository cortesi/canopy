//! The terminal host of `canopyctl run --pty`, as a process of its own.

#[cfg(test)]
mod tests {
    use std::{
        fs, io,
        path::{Path, PathBuf},
        process::Stdio,
        time::Duration,
    };

    use anyhow::{Context, Result};
    use canopy::CanopyBuilder;
    use canopy_mcp::{AppMetadata, READY_LINE, ResetPolicy, serve_uds};
    use tokio::{
        io::AsyncWriteExt as _,
        net::UnixStream,
        process::Command,
        time::{sleep, timeout},
    };

    /// Bounds each step, so a regression fails instead of hanging.
    const BOUND: Duration = Duration::from_secs(30);

    /// Return the socket in `dir` on which a host waits for its app.
    async fn ready_socket(dir: &Path) -> PathBuf {
        loop {
            let mut paths = fs::read_dir(dir)
                .into_iter()
                .flatten()
                .filter_map(|entry| Some(entry.ok()?.path()));
            if let Some(ready) =
                paths.find(|path| path.extension().is_some_and(|name| name == "ready"))
            {
                return ready;
            }
            sleep(Duration::from_millis(1)).await;
        }
    }

    /// Tell the host that waits at `ready` that its app serves automation. The
    /// socket file is there a moment before the host listens on it.
    async fn report_ready(ready: &Path) -> io::Result<()> {
        let mut stream = loop {
            match UnixStream::connect(ready).await {
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    sleep(Duration::from_millis(1)).await;
                }
                connected => break connected?,
            }
        };
        stream.write_all(READY_LINE.as_bytes()).await
    }

    #[tokio::test]
    async fn regression_a_host_that_cannot_print_its_socket_leaves_none() -> Result<()> {
        // A short path, because the path of a socket has a small bound.
        let project = tempfile::tempdir_in("/tmp")?;
        let (reader, closed) = io::pipe()?;
        drop(reader);
        let host = Command::new(env!("CARGO_BIN_EXE_canopyctl"))
            .args(["run", "--pty", "80x24", "--", "sh", "-c", "exec cat"])
            .current_dir(project.path())
            .stdin(Stdio::null())
            .stdout(closed)
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        // The test serves automation for the app, which only holds its
        // terminal.
        let ready = timeout(BOUND, ready_socket(&project.path().join("tmp")))
            .await
            .context("the host starts its app")?;
        let socket = ready.with_extension("sock");
        let app = serve_uds(
            &socket,
            CanopyBuilder::new().build()?.automation_handle(),
            AppMetadata {
                app: "canopyctl-test".into(),
                reset: ResetPolicy::External,
            },
        )?;
        timeout(BOUND, report_ready(&ready)).await??;
        let output = timeout(BOUND, host.wait_with_output()).await??;
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{errors}");
        assert!(errors.contains("Broken pipe"), "{errors}");
        let control = ready.with_extension("sock.term");
        for left in [&socket, &control] {
            assert!(!left.exists(), "{} stays", left.display());
        }
        app.stop()?;
        Ok(())
    }
}
