//! `hive-certs`: creates the CA and the mTLS certificates.
//!
//! ```text
//! hive-certs ca                                   # certs/ca.pem, ca.key
//! hive-certs server --san localhost --san cc-gateway --san 127.0.0.1
//!                                                 # certs/gateway.pem, gateway.key
//! hive-certs client --hive-id 1                   # certs/hive-1.pem, hive-1.key
//! ```

use std::{
    fs::{self, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, bail};
use clap::{Parser, Subcommand};
use hive_certs::Authority;

#[derive(Parser)]
#[command(
    version,
    about = "A private CA and mTLS certificates for cc-gateway and hives"
)]
struct Cli {
    /// Directory with the certificates.
    #[arg(long, default_value = "certs", global = true)]
    dir: PathBuf,
    /// Overwrite existing files.
    #[arg(long, global = true)]
    force: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create the CA: ca.pem (give to everyone) and ca.key (keep secret).
    Ca,
    /// Create the gateway's server certificate, signed by the CA.
    Server {
        /// File name and certificate CN.
        #[arg(long, default_value = "gateway")]
        name: String,
        /// DNS name or IP that hives connect to; repeat for several.
        #[arg(long = "san", required = true)]
        subject_alt_names: Vec<String>,
    },
    /// Create a hive's client certificate (CN = hive ID), signed by the CA.
    Client {
        #[arg(long)]
        hive_id: String,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    fs::create_dir_all(&cli.dir)
        .with_context(|| format!("cannot create {}", cli.dir.display()))?;

    let (name, pem) = match &cli.command {
        Command::Ca => (
            "ca".to_owned(),
            Authority::generate("HiveMind Emulator CA")?.1,
        ),
        Command::Server {
            name,
            subject_alt_names,
        } => (
            name.clone(),
            load_ca(&cli.dir)?.server(name, subject_alt_names)?,
        ),
        Command::Client { hive_id } => (
            format!("hive-{hive_id}"),
            load_ca(&cli.dir)?.client(hive_id)?,
        ),
    };

    let cert_path = cli.dir.join(format!("{name}.pem"));
    let key_path = cli.dir.join(format!("{name}.key"));
    write(&cert_path, &pem.cert, cli.force, false)?;
    write(&key_path, &pem.key, cli.force, true)?;
    println!("{}\n{}", cert_path.display(), key_path.display());
    Ok(())
}

fn load_ca(dir: &Path) -> anyhow::Result<Authority> {
    let read = |file: &str| {
        let path = dir.join(file);
        fs::read_to_string(&path).with_context(|| {
            format!("cannot read {} (run `hive-certs ca` first)", path.display())
        })
    };
    Ok(Authority::load(&read("ca.pem")?, &read("ca.key")?)?)
}

/// Writes a file; private keys are readable by the owner only.
fn write(path: &Path, contents: &str, force: bool, secret: bool) -> anyhow::Result<()> {
    if path.exists() && !force {
        bail!("{} exists; use --force to overwrite", path.display());
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = secret;
    let mut file = options
        .open(path)
        .with_context(|| format!("cannot write {}", path.display()))?;
    file.write_all(contents.as_bytes())?;
    Ok(())
}
