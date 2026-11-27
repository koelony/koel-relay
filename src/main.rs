use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use koel_connect::{EndpointAddr, EndpointId, Node, RelayUrl, SecretKey, Transport};

#[derive(Parser)]
#[command(about = "Run a synthetic KoelRelay request between explicitly paired devices")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a device key if needed and print its public Endpoint ID.
    Id { identity: PathBuf },
    /// Run the synthetic echo host until Ctrl-C.
    Serve {
        #[arg(long)]
        identity: PathBuf,
        #[arg(long, required = true)]
        allow: Vec<EndpointId>,
        #[command(flatten)]
        route: Route,
    },
    /// Send one synthetic message to a pinned host.
    Request {
        #[arg(long)]
        identity: PathBuf,
        #[arg(long)]
        host: EndpointId,
        #[arg(long, required_unless_present = "relay", conflicts_with = "relay")]
        addr: Option<SocketAddr>,
        #[arg(long)]
        message: String,
        #[command(flatten)]
        route: Route,
    },
}

#[derive(Args)]
struct Route {
    /// Local UDP socket to bind in LAN mode, e.g. 127.0.0.1:0.
    #[arg(long, required_unless_present = "relay", conflicts_with = "relay")]
    bind: Option<SocketAddr>,

    /// Explicit HTTPS iroh relay for both peers.
    #[arg(long)]
    relay: Option<RelayUrl>,
}

impl Route {
    fn transport(self) -> Transport {
        match (self.bind, self.relay) {
            (Some(bind), None) => Transport::Lan { bind },
            (None, Some(url)) => Transport::RelayOnly { url },
            _ => unreachable!("clap requires exactly one transport"),
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Id { identity } => {
            let key = load_or_create_identity(&identity)
                .with_context(|| format!("open identity {}", identity.display()))?;
            println!("{}", key.public());
        }
        Command::Serve {
            identity,
            allow,
            route,
        } => {
            let transport = route.transport();
            if let Transport::Lan { bind } = &transport {
                ensure!(
                    !bind.ip().is_unspecified(),
                    "bind the host to a concrete IP address"
                );
            }
            let node = Node::bind(read_identity(&identity)?, transport).await?;
            let host = node.serve(HashSet::from_iter(allow), |_, payload| async move {
                Ok(payload)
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
        }
        Command::Request {
            identity,
            host,
            addr,
            message,
            route,
        } => {
            let transport = route.transport();
            let target = match &transport {
                Transport::Lan { .. } => EndpointAddr::new(host)
                    .with_ip_addr(addr.expect("clap requires --addr in LAN mode")),
                Transport::RelayOnly { url } => EndpointAddr::new(host).with_relay_url(url.clone()),
            };
            let node = Node::bind(read_identity(&identity)?, transport).await?;
            let result = async {
                let mut session = node.connect(target).await?;
                let payload = session.request(message.as_bytes()).await?;
                eprintln!("path={:?}", session.selected_path());
                Ok::<_, koel_connect::Error>(payload)
            }
            .await;
            node.close().await;
            println!("{}", String::from_utf8(result?)?);
        }
    }
    Ok(())
}

fn load_or_create_identity(path: &Path) -> Result<SecretKey> {
    match File::open(path) {
        Ok(file) => return decode_identity(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let key = SecretKey::generate();
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(&key.to_bytes())?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => Ok(key),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => read_identity(path),
        Err(error) => Err(error.into()),
    }
}

fn read_identity(path: &Path) -> Result<SecretKey> {
    let file = File::open(path).with_context(|| format!("open identity {}", path.display()))?;
    decode_identity(file).with_context(|| format!("read identity {}", path.display()))
}

fn decode_identity(mut file: File) -> Result<SecretKey> {
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() == 32,
        "expected a 32-byte identity file"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "identity file must be owner-only (chmod 600)"
        );
    }

    let mut bytes = [0; 32];
    file.read_exact(&mut bytes)?;
    Ok(SecretKey::from_bytes(&bytes))
}
