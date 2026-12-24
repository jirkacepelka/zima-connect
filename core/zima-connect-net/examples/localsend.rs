//! LocalSend on its own, without pairing or any other part of Zima Connect.
//!
//! ```text
//! cargo run -p zima-connect-net --example localsend -- receive ./received
//! cargo run -p zima-connect-net --example localsend -- send photo.jpg "Name of the device"
//! ```

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Result};
use zima_connect_net::localsend::{Config, LocalSend, LsEvent, PORT};
use zima_connect_net::{next_event, Next};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (receive_dir, port) = match args[..] {
        ["receive", dir] => (PathBuf::from(dir), PORT),
        ["send", ..] => (std::env::temp_dir(), 0),
        _ => bail!("usage: localsend receive <folder> | send <path> <device>"),
    };
    let ls = LocalSend::start(Config {
        // Holds the identity: two programs with the same one do not see each other.
        data_dir: std::env::temp_dir().join(format!("zc-example-localsend-{}", args[0])),
        receive_dir,
        alias: "Zima Connect example".into(),
        model: std::env::consts::OS.into(),
        device_type: "headless".into(),
        port,
        discovery: true,
    })
    .await?;

    if let ["send", path, name] = args[..] {
        ls.look_around();
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Some(to) = ls.peers().into_iter().find(|p| p.alias == name) {
                ls.send(&to, &[path.into()]).await?;
                println!("sent to {}", to.alias);
                return Ok(());
            }
        }
        bail!("{name} is not on this network");
    }

    let mut events = ls.subscribe();
    ls.show_for(Duration::from_secs(600)); // nobody sees the device otherwise
    println!("visible for 10 minutes on port {}", ls.port());
    while let Some(e) = next_event(&mut events).await {
        match e {
            Next::Event(LsEvent::Incoming {
                session,
                from,
                files,
            }) => {
                // A real program asks the person here.
                println!("{from} sends {} files", files.len());
                ls.decide(&session, true)?;
            }
            Next::Event(e) => println!("{e:?}"),
            Next::Missed(n) => println!("{n} events lost"),
        }
    }
    Ok(())
}
