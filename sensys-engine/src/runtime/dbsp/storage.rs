//! Checkpoints on disk.
//!
//! A store is a directory we own:
//!
//! ```text
//! <dir>/dbsp/           DBSP's storage: the rows of every relation
//! <dir>/checkpoint.json the manifest: which DBSP checkpoint is current,
//!                       what program wrote it, and each session's tip
//! ```
//!
//! The manifest is what makes a checkpoint exist. DBSP writes its checkpoint
//! first; the manifest is then replaced in one rename. A crash in between
//! leaves the old manifest, which still names the old DBSP checkpoint (old
//! checkpoints are removed only after the rename).
//!
//! Session tips (last step, newest time, seen ids) are not rows of any
//! relation and outlive the rows they came from, so they are kept in the
//! manifest.

use crate::core_ir::eval::admit::Tip;
use crate::core_ir::CoreProgram;
use dbsp::circuit::{CircuitConfig, CircuitStorageConfig, StorageCacheConfig, StorageConfig, StorageOptions};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Bumped when stored rows or this file change shape.
const FORMAT: u32 = 1;

#[derive(Serialize, Deserialize)]
pub(crate) struct Manifest {
    format: u32,
    /// The engine that wrote it.
    engine: String,
    /// SHA-256 of the program's canonical artifact.
    program: String,
    /// The DBSP checkpoint to start from.
    pub checkpoint: uuid::Uuid,
    sessions: BTreeMap<String, StoredTip>,
}

#[derive(Serialize, Deserialize)]
struct StoredTip {
    last_step: Option<u64>,
    watermark: Option<String>,
    ids: BTreeSet<String>,
}

pub(crate) struct Store {
    dir: PathBuf,
    program: String,
}

fn failed(what: &str, path: &Path, error: impl std::fmt::Display) -> String {
    format!("{what} `{}`: {error}", path.display())
}

/// The identity of a program for stored state: rows are filed by its scans.
fn fingerprint(program: &CoreProgram) -> Result<String, String> {
    let bytes = crate::Compiled(program.clone()).to_cbor().map_err(|e| e.to_string())?;
    Ok(crate::artifact::sha256_hex(&bytes))
}

impl Store {
    pub(crate) fn new(dir: &Path, program: &CoreProgram) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| failed("cannot create", dir, e))?;
        Ok(Self { dir: dir.to_path_buf(), program: fingerprint(program)? })
    }

    fn manifest(&self) -> PathBuf {
        self.dir.join("checkpoint.json")
    }

    fn rows(&self) -> PathBuf {
        self.dir.join("dbsp")
    }

    /// The current checkpoint, if the store has one. Refuses a checkpoint
    /// that another program or an incompatible engine wrote.
    pub(crate) fn load(&self) -> Result<Option<Manifest>, String> {
        let path = self.manifest();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(failed("cannot read", &path, e)),
        };
        let manifest: Manifest = serde_json::from_str(&text).map_err(|e| failed("cannot read", &path, e))?;
        if manifest.format != FORMAT {
            return Err(format!(
                "`{}` was written in store format {} by engine {}; this engine reads format {FORMAT}",
                self.dir.display(),
                manifest.format,
                manifest.engine
            ));
        }
        if manifest.program != self.program {
            return Err(format!(
                "`{}` holds the state of a different program (artifact {}, this one is {})",
                self.dir.display(),
                &manifest.program[..12],
                &self.program[..12]
            ));
        }
        Ok(Some(manifest))
    }

    /// The circuit configuration: storage in this store, starting from
    /// `manifest`'s checkpoint, or from nothing.
    pub(crate) fn config(&self, manifest: Option<&Manifest>) -> Result<CircuitConfig, String> {
        let rows = self.rows();
        if manifest.is_none() && rows.exists() {
            // Files without a manifest belong to no checkpoint. DBSP would
            // not read them; this only gives the space back.
            fs::remove_dir_all(&rows).map_err(|e| failed("cannot clear", &rows, e))?;
        }
        fs::create_dir_all(&rows).map_err(|e| failed("cannot create", &rows, e))?;
        let storage = CircuitStorageConfig::for_config(
            StorageConfig { path: rows.to_string_lossy().into_owned(), cache: StorageCacheConfig::default() },
            StorageOptions::default(),
        )
        .map_err(|e| failed("cannot open", &rows, e))?
        .with_init_checkpoint(manifest.map(|m| m.checkpoint));
        Ok(CircuitConfig::with_workers(1).with_storage(Some(storage)))
    }

    /// Makes `checkpoint` the current one.
    pub(crate) fn publish(&self, checkpoint: uuid::Uuid, tips: &BTreeMap<String, Tip>) -> Result<(), String> {
        let sessions = tips
            .iter()
            .map(|(session, tip)| {
                let stored = StoredTip {
                    last_step: tip.last_step,
                    watermark: tip.watermark.as_ref().map(|w| w.to_string()),
                    ids: tip.ids.clone(),
                };
                (session.clone(), stored)
            })
            .collect();
        let manifest = Manifest {
            format: FORMAT,
            engine: env!("CARGO_PKG_VERSION").into(),
            program: self.program.clone(),
            checkpoint,
            sessions,
        };
        let text = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
        let (path, temporary) = (self.manifest(), self.dir.join("checkpoint.json.new"));
        let write = || -> std::io::Result<()> {
            let mut file = fs::File::create(&temporary)?;
            file.write_all(&text)?;
            file.sync_all()?;
            fs::rename(&temporary, &path)?;
            fs::File::open(&self.dir)?.sync_all()
        };
        write().map_err(|e| failed("cannot write", &path, e))
    }
}

impl Manifest {
    pub(crate) fn tips(&self) -> Result<BTreeMap<String, Tip>, String> {
        self.sessions
            .iter()
            .map(|(session, stored)| {
                let watermark = match &stored.watermark {
                    Some(text) => Some(text.parse().map_err(|_| format!("bad watermark `{text}` in the checkpoint"))?),
                    None => None,
                };
                Ok((session.clone(), Tip { last_step: stored.last_step, watermark, ids: stored.ids.clone() }))
            })
            .collect()
    }
}
