#![forbid(unsafe_code)]

pub mod format;
pub mod query;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub use format::{
    GeoLevel, GeoNode, LexemeSynRef, NLX1_HEADER_SIZE, NLX1_MAGIC, NLX1_VERSION, NO_GEO_PARENT,
    Nlx1Builder, Nlx1Error, Nlx1Header, RelKind, SurfaceKind, SynsetEdge, normalize_key,
};
pub use query::{ExpansionTerm, IndexTag, LexemeLookup, Nlx1Lexicon, WhTarget, detect_wh_targets};

static DEFAULT_LEXICON: OnceLock<Option<Nlx1Lexicon>> = OnceLock::new();

pub fn default_lexicon() -> Option<&'static Nlx1Lexicon> {
    DEFAULT_LEXICON
        .get_or_init(|| {
            for candidate in default_lexicon_candidates() {
                if candidate.is_file()
                    && let Ok(lex) = Nlx1Lexicon::open_mmap(&candidate)
                {
                    return Some(lex);
                }
            }
            None
        })
        .as_ref()
}

pub fn default_lexicon_candidates() -> Vec<PathBuf> {
    if let Ok(p) = std::env::var("NORMA_LEXICON_PATH")
        && !p.trim().is_empty()
    {
        return vec![PathBuf::from(p)];
    }
    let mut out = Vec::with_capacity(5);
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        out.push(dir.join("norma_lexicon_v3.nlx"));
        out.push(dir.join("../../.local_cache/norma_lexicon_v3.nlx"));
    }
    if let Ok(home) = std::env::var("HOME") {
        out.push(Path::new(&home).join(".local/share/norma/norma_lexicon_v3.nlx"));
    }
    out.push(PathBuf::from(".local_cache/norma_lexicon_v3.nlx"));
    // A distributed binary must not search the packager's source checkout.
    if option_env!("NORMA_DISTRIBUTION").is_none() {
        out.push(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local_cache/norma_lexicon_v3.nlx"),
        );
    }
    out
}
