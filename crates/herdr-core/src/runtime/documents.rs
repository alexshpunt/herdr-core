//! Versioned documents with per-name writes and a legacy checkpoint for rollback.
use crate::api::DocGetResult;
use crate::paths::{read_state, write_atomic};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;

#[derive(Default)]
pub(crate) struct Documents {
    records: BTreeMap<String, DocGetResult>,
    needs_checkpoint: bool,
}

impl Documents {
    pub fn load(state: &Path) -> io::Result<Self> {
        let mut docs = Self { records: read_or_quarantine(&state.join("docs.json")), ..Default::default() };
        let entries = match std::fs::read_dir(state.join("docs")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(docs),
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let file = entry.file_name();
            let Some(name) = file.to_str().and_then(|n| n.strip_prefix("doc-")?.strip_suffix(".json")) else {
                continue;
            };
            if crate::addr::check_name(name).is_err() {
                continue;
            }
            if let Some(record) = read_or_quarantine::<Option<DocGetResult>>(&entry.path())
                // On an equal version the legacy checkpoint wins, including after a downgrade.
                && docs.records.get(name).is_none_or(|old| record.version > old.version)
            {
                docs.records.insert(name.to_owned(), record);
                docs.needs_checkpoint = true;
            }
        }
        Ok(docs)
    }

    pub fn get(&self, name: &str) -> Option<&DocGetResult> {
        self.records.get(name)
    }

    /// The caller validates the name and holds the core lock through CAS and event publication.
    pub fn save(&mut self, state: &Path, name: &str, record: DocGetResult) -> io::Result<()> {
        let directory = state.join("docs");
        std::fs::create_dir_all(&directory)?;
        write_atomic(&directory.join(format!("doc-{name}.json")), &serde_json::to_vec(&record)?)?;
        self.records.insert(name.to_owned(), record);
        self.needs_checkpoint = true;
        Ok(())
    }

    pub fn checkpoint(&mut self, state: &Path) -> io::Result<()> {
        if self.needs_checkpoint {
            write_atomic(&state.join("docs.json"), &serde_json::to_vec(&self.records)?)?;
            self.needs_checkpoint = false;
        }
        Ok(())
    }
}

fn read_or_quarantine<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    read_state(path).unwrap_or_else(|e| {
        let _ = writeln!(io::stderr(), "core: cannot load documents: {e}");
        if let Some(extension) = path.extension()
            && let Err(e) = std::fs::rename(path, path.with_extension(format!("{}.bad", extension.to_string_lossy())))
        {
            let _ = writeln!(io::stderr(), "core: cannot quarantine documents: {e}");
        }
        T::default()
    })
}
