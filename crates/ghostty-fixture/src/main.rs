#![deny(unsafe_code)]
//! Drive the normal Canopy terminal session from itty's transparent PTY relay.
//! Commands use a separate Unix socket. An APC after each frame tells the relay
//! exactly which output precedes a checkpoint, even when the socket wins a
//! race.

#[cfg(unix)]
mod capture;
mod columns;
mod help;
mod modal;
mod scene;

#[cfg(unix)]
mod session;

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    session::run()
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("the Ghostty comparison requires Unix domain sockets")
}
