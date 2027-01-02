//! Serves shared connections outside the daemon, to try the scripts by hand:
//! `cargo run -p codado-ssh --example front <folder> <codado program>`, then the lines it prints.

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1).map(std::path::PathBuf::from);
    let (Some(dir), Some(codado)) = (args.next(), args.next()) else { return Err(std::io::Error::other("front <folder> <codado>")) };
    let dir = codado_ssh::shim::install(&dir, &codado)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let secret = format!("{:032x}{:032x}", rand::random::<u128>(), rand::random::<u128>());
    println!("export {}={}/{secret}", codado_ssh::ENV, listener.local_addr()?);
    println!("PATH='{}':\"$PATH\"", codado_ssh::shim::shell_path(&dir));
    println!("PowerShell: $env:{}='{}/{secret}'; $env:PATH='{};'+$env:PATH", codado_ssh::ENV, listener.local_addr()?, dir.join("win").display());
    codado_ssh::serve(listener, secret, codado_ssh::Pool::new(codado_ssh::Limits::default())).await;
    Ok(())
}
