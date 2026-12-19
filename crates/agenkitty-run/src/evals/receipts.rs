//! One writer per folder. A restart learns the times as it reads the
//! receipts, so neither the queue nor a pass depends on a second file.

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use tokio::io::AsyncWriteExt as _;

use super::{EnvironmentDigest, EvalJob, Measurements, Outcome, Receipt};

pub(super) struct Receipts {
    file: tokio::fs::File,
    writable: bool,
    passes: HashMap<String, HashSet<Vec<String>>>,
    pub times: Measurements,
}

impl Receipts {
    pub fn open(folder: &Path, environment: &EnvironmentDigest) -> Result<Self> {
        let path = folder.join("receipts.jsonl");
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&path)?;
        file.try_lock()
            .with_context(|| format!("Could not lock {}", path.display()))?;
        let mut receipts = Self {
            file: tokio::fs::File::from_std(file.try_clone()?),
            writable: true,
            passes: HashMap::new(),
            times: Measurements::default(),
        };
        let mut offset = 0;
        for (i, line) in BufReader::new(&file).split(b'\n').enumerate() {
            let line = line?;
            if !line.iter().all(u8::is_ascii_whitespace) {
                match serde_json::from_slice::<Receipt>(&line) {
                    Ok(receipt) => {
                        if &receipt.environment == environment {
                            receipts.remember(&receipt);
                        }
                    }
                    Err(_) if offset + line.len() as u64 == file.metadata()?.len() => {
                        // A crash can cut a character as well as a line. Remove
                        // just those bytes before the next append.
                        file.set_len(offset)?;
                        file.sync_data()?;
                        break;
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("Line {} of {} doesn't read", i + 1, path.display())
                        });
                    }
                }
            }
            offset += line.len() as u64 + 1;
        }
        // A complete receipt can also be missing just its newline.
        if offset > file.metadata()?.len() {
            file.write_all(b"\n")?;
            file.sync_data()?;
        }
        Ok(receipts)
    }

    fn remember(&mut self, receipt: &Receipt) {
        self.times
            .record(&receipt.commands, &receipt.environment, receipt.elapsed);
        if receipt.outcome == Outcome::Passed {
            self.passes
                .entry(receipt.tree.clone())
                .or_default()
                .insert(receipt.commands.clone());
        }
    }

    pub fn passed(&self, job: &EvalJob) -> bool {
        self.passes
            .get(&job.tree)
            .is_some_and(|commands| commands.contains(&job.commands))
    }

    pub async fn add(&mut self, receipt: &Receipt) -> Result<()> {
        let mut line = serde_json::to_vec(receipt)?;
        line.push(b'\n');
        // Don't append behind a short write. Reopening repairs the tail.
        ensure!(self.writable, "Reopen the eval log after a failed write");
        self.writable = false;
        self.file.write_all(&line).await?;
        self.file.flush().await?;
        self.file.sync_data().await?;
        self.writable = true;
        self.remember(receipt);
        Ok(())
    }
}
