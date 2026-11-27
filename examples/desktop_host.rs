//! A small application embedding KoelRelay with a synthetic request handler.
use std::{collections::HashSet, net::SocketAddr, path::PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use koel_relay::{EndpointId, Node, RelayUrl, SecretKey, Transport};

#[derive(Parser)]
struct Args {
    /// Identity file produced by the `koel-relay id` command.
    #[arg(long)]
    identity: PathBuf,
    /// Verified public ID of an approved client. May be repeated.
    #[arg(long, required = true)]
    allow: Vec<EndpointId>,
    /// Concrete local UDP socket for direct transport.
    #[arg(long, required_unless_present = "relay", conflicts_with = "relay")]
    bind: Option<SocketAddr>,
    /// Explicit HTTPS relay for both peers.
    #[arg(long)]
    relay: Option<RelayUrl>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let bytes: [u8; 32] = std::fs::read(&args.identity)
        .with_context(|| format!("read {}", args.identity.display()))?
        .try_into()
        .map_err(|_| anyhow::anyhow!("identity must contain exactly 32 bytes"))?;
    let key = SecretKey::from_bytes(&bytes);
    let transport = match (args.bind, args.relay) {
        (Some(bind), None) => {
            ensure!(
                !bind.ip().is_unspecified(),
                "bind the host to a concrete IP address"
            );
            Transport::Lan { bind }
        }
        (None, Some(url)) => Transport::RelayOnly { url },
        _ => unreachable!("clap requires exactly one transport"),
    };

    let node = Node::bind(key, transport).await?;
    let approved = HashSet::from_iter(args.allow);
    let host = node.serve(approved, |_, payload| async move {
        Ok(format!("received {} bytes", payload.len()).into_bytes())
    });
    println!("host={}", host.addr().id);
    for addr in host.addr().ip_addrs() {
        println!("addr={addr}");
    }
    for url in host.addr().relay_urls() {
        println!("relay={url}");
    }
    tokio::signal::ctrl_c().await?;
    host.shutdown().await?;
    Ok(())
}
