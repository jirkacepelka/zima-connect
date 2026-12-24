//! The smallest useful device: pairs, sends, receives. See docs/implementing.md.
//!
//! ```text
//! cargo run -p zima-connect-net --example device -- ./a listen
//! cargo run -p zima-connect-net --example device -- ./b pair zc1-…
//! cargo run -p zima-connect-net --example device -- ./b text "hello"
//! cargo run -p zima-connect-net --example device -- ./b file photo.jpg
//! ```
//! With `ZC_LAN=1` it stays on the local network.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use zima_connect_net::{next_event, Event, Next, Node, NodeConfig};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let [dir, command, rest @ ..] = &args[..] else {
        bail!("usage: device <folder> listen | pair <code> | text <text> | file <path>");
    };
    let node = Node::start(NodeConfig {
        data_dir: Path::new(dir).join("data"),
        download_dir: Path::new(dir).join("received"),
        device_name: format!("Example {dir}"),
        platform: std::env::consts::OS.into(),
        internet: std::env::var_os("ZC_LAN").is_none(),
        hub: None,
    })
    .await?;

    match (*command, rest) {
        ("listen", []) => {
            let mut events = node.subscribe();
            println!("code: {}", node.pairing_ticket().await?);
            while let Some(e) = next_event(&mut events).await {
                match e {
                    Next::Event(Event::Paired { peer }) => println!("paired with {}", peer.name),
                    Next::Event(Event::Clipboard {
                        from_name, text, ..
                    }) => println!("{from_name}: {text}"),
                    Next::Event(Event::FileReceived {
                        from_name, path, ..
                    }) => println!("file from {from_name}: {path}"),
                    Next::Event(other) => println!("{other:?}"),
                    // The program was too slow: read the current state again.
                    Next::Missed(n) => println!("{n} events lost, {:?}", node.contacts()),
                }
            }
        }
        ("pair", [code]) => println!("paired with {}", node.pair(code).await?.name),
        ("text", [text]) => {
            for c in node.contacts() {
                let how = node.send_clipboard(&c.id, text.to_string()).await?;
                println!("{}: {how:?}", c.name);
            }
        }
        ("file", [path]) => {
            for c in node.contacts() {
                let how = node.send_file(&c.id, &PathBuf::from(path)).await?;
                println!("{}: {how:?}", c.name);
            }
        }
        _ => bail!("unknown command"),
    }
    node.shutdown().await;
    Ok(())
}
