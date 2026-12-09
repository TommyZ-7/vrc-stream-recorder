// SPDX-License-Identifier: GPL-3.0-or-later

//! Release maintenance tasks: update signing keys, sign `latest.json`, and
//! verify a detached signature.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use vrc_updater::{
    default_public_key, parse_public_key, parse_signing_key, sign_manifest, verify_manifest,
};

const USAGE: &str = "\
usage: xtask <command> [options]

commands:
  keygen --out <path> [--force]
      Generate an Ed25519 signing key. Writes the base64 32-byte seed with
      mode 0600 and prints the base64 public key. The private key must not be
      committed.

  sign-manifest --key <path> --in <path> --out <path>
      Sign the exact input bytes and write a base64 detached signature.

  verify-manifest --manifest <path> --sig <path> [--public-key <base64|path>]
      Verify a detached signature. Without --public-key, use the key embedded
      in vrc-updater at build time.
";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("xtask: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let command = args
        .next()
        .ok_or_else(|| format!("missing command\n\n{USAGE}"))?;
    let options = Options::parse(args)?;

    match command.as_str() {
        "keygen" => keygen(&options),
        "sign-manifest" => sign_manifest_command(&options),
        "verify-manifest" => verify_manifest_command(&options),
        "help" | "-h" | "--help" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    }
}

fn keygen(options: &Options) -> Result<(), String> {
    let out = PathBuf::from(options.required("out")?);
    let force = options.flag("force");
    if out.exists() && !force {
        return Err(format!(
            "{} already exists; pass --force to replace it",
            out.display()
        ));
    }
    if let Some(parent) = out.parent().filter(|path| !path.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }

    let mut seed = [0_u8; 32];
    getrandom::getrandom(&mut seed).map_err(|err| format!("read random seed: {err}"))?;
    let signing = SigningKey::from_bytes(&seed);

    let mut file = create_private_file(&out, force)?;
    writeln!(file, "{}", STANDARD.encode(seed))
        .map_err(|err| format!("write {}: {err}", out.display()))?;
    file.sync_all()
        .map_err(|err| format!("sync {}: {err}", out.display()))?;
    drop(file);
    restrict_permissions(&out)?;

    println!("wrote signing key to {}", out.display());
    println!(
        "public key: {}",
        STANDARD.encode(signing.verifying_key().to_bytes())
    );
    Ok(())
}

fn sign_manifest_command(options: &Options) -> Result<(), String> {
    let key_path = options.required("key")?;
    let input_path = options.required("in")?;
    let output_path = options.required("out")?;

    let key_text = fs::read_to_string(key_path)
        .map_err(|err| format!("read signing key {key_path}: {err}"))?;
    let signing = parse_signing_key(&key_text)
        .map_err(|err| format!("parse signing key {key_path}: {err}"))?;
    let bytes = fs::read(input_path).map_err(|err| format!("read manifest {input_path}: {err}"))?;
    let signature = sign_manifest(&bytes, &signing);
    fs::write(output_path, format!("{signature}\n"))
        .map_err(|err| format!("write signature {output_path}: {err}"))?;

    println!("signed {input_path} -> {output_path}");
    Ok(())
}

fn verify_manifest_command(options: &Options) -> Result<(), String> {
    let manifest_path = options.required("manifest")?;
    let signature_path = options.required("sig")?;

    let key = match options.get("public-key") {
        Some(value) => {
            let encoded = if Path::new(value).is_file() {
                fs::read_to_string(value)
                    .map_err(|err| format!("read public key {value}: {err}"))?
            } else {
                value.to_owned()
            };
            parse_public_key(&encoded).map_err(|err| format!("parse public key: {err}"))?
        }
        None => default_public_key().map_err(|err| format!("load embedded public key: {err}"))?,
    };

    let bytes =
        fs::read(manifest_path).map_err(|err| format!("read manifest {manifest_path}: {err}"))?;
    let signature = fs::read_to_string(signature_path)
        .map_err(|err| format!("read signature {signature_path}: {err}"))?;
    verify_manifest(&bytes, &signature, &key)
        .map_err(|err| format!("verify {manifest_path}: {err}"))?;

    println!("signature valid: {manifest_path}");
    Ok(())
}

fn create_private_file(path: &Path, replace: bool) -> Result<File, String> {
    if replace {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("remove {}: {err}", path.display())),
        }
    }

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
        .open(path)
        .map_err(|err| format!("create {}: {err}", path.display()))
}

fn restrict_permissions(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|err| format!("chmod 0600 {}: {err}", path.display()))?;
    }
    Ok(())
}

struct Options {
    values: HashMap<String, String>,
}

impl Options {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut values = HashMap::new();
        let mut args = args.peekable();
        while let Some(arg) = args.next() {
            let Some(body) = arg.strip_prefix("--") else {
                return Err(format!("unexpected argument `{arg}`\n\n{USAGE}"));
            };
            if let Some((name, value)) = body.split_once('=') {
                values.insert(name.to_owned(), value.to_owned());
            } else if body == "force" {
                values.insert(body.to_owned(), "true".to_owned());
            } else {
                let value = args
                    .next()
                    .ok_or_else(|| format!("missing value for --{body}\n\n{USAGE}"))?;
                values.insert(body.to_owned(), value);
            }
        }
        Ok(Self { values })
    }

    fn required(&self, name: &str) -> Result<&str, String> {
        self.get(name)
            .ok_or_else(|| format!("missing required --{name}\n\n{USAGE}"))
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn flag(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }
}
