//! No speaker embeddings on Windows: the model is a Core ML one, run by the Mac's Swift helper.
//! The Souffleur's lines from the computer's sound stay "Andere".

use std::path::Path;

use anyhow::{Result, bail};

pub struct Embedder;

impl Embedder {
    pub fn load(_bundle: &Path) -> Result<Self> {
        bail!("telling speakers apart needs a Mac (Core ML)")
    }

    pub fn embed(&mut self, _samples: &[f32]) -> Result<Vec<f32>> {
        bail!("telling speakers apart needs a Mac (Core ML)")
    }

    pub fn memory_mb(&self) -> Option<f64> {
        None
    }
}
