//! Speaker embeddings for the Souffleur's "Sprecher 1, 2, …": WeSpeaker ResNet34 in Core ML, run
//! by the Swift helper (`dictate-ane speakers-serve <bundle>`, FluidAudio's EmbeddingExtractor,
//! Neural Engine). One embedding per utterance; the clustering is the core's
//! (`core/src/speakers.rs`).
//!
//! Protocol: "embed <n>\n" plus n little-endian f32 (16 kHz mono); answer "ok [256 floats]" or
//! "error <message>". It prints "ready <seconds>" or "error <message>" first.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};

pub struct Embedder {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Embedder {
    /// Starts the helper on the model bundle (`wespeaker_v2.mlmodelc`).
    pub fn load(bundle: &Path) -> Result<Self> {
        Self::start(&super::ane::helper(), bundle)
    }

    fn start(helper: &Path, bundle: &Path) -> Result<Self> {
        let mut child = Command::new(helper)
            .arg("speakers-serve")
            .arg(bundle)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("start dictate-ane speakers-serve")?;
        let input = child.stdin.take().context("helper stdin")?;
        let output = BufReader::new(child.stdout.take().context("helper stdout")?);
        let mut embedder = Embedder {
            child,
            input,
            output,
        };
        let first = embedder.line()?;
        match first.strip_prefix("ready ") {
            Some(seconds) => eprintln!("speaker embeddings ready ({seconds} s)"),
            None => bail!("{}", first.strip_prefix("error ").unwrap_or(&first)),
        }
        Ok(embedder)
    }

    fn line(&mut self) -> Result<String> {
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            let status = self.child.try_wait().ok().flatten();
            bail!("the speaker helper ended ({status:?})");
        }
        Ok(line.trim_end().to_string())
    }

    /// The embedding of one utterance (16 kHz mono).
    pub fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        if samples.is_empty() {
            bail!("no audio");
        }
        let body: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        writeln!(self.input, "embed {}", samples.len())?;
        self.input.write_all(&body)?;
        self.input.flush()?;
        let answer = self.line()?;
        match answer.split_once(' ') {
            Some(("ok", json)) => Ok(serde_json::from_str(json)?),
            Some(("error", message)) => Err(anyhow!("{message}")),
            _ => bail!("unexpected answer {answer:?}"),
        }
    }
}

impl Embedder {
    /// The helper's resident memory (for `dictate souffleur speakers`).
    pub fn memory_mb(&self) -> Option<f64> {
        let out = Command::new("ps")
            .args(["-o", "rss=", "-p", &self.child.id().to_string()])
            .output()
            .ok()?;
        let kb: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
        Some(kb / 1024.0)
    }
}

impl Drop for Embedder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The protocol against a stand-in helper (a shell script), no model needed.
    #[test]
    fn talks_to_the_helper() {
        let dir =
            std::env::temp_dir().join(format!("dictate-speakers-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("dictate-ane");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             [ \"$1\" = speakers-serve ] || { echo 'error wrong command'; exit 1; }\n\
             echo 'ready 0.2'\n\
             while read -r cmd n; do\n\
               head -c $((n * 4)) >/dev/null\n\
               if [ \"$n\" -gt 3 ]; then echo \"ok [$n,0.5,-1]\"; else echo 'error too short'; fi\n\
             done\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut embedder = Embedder::start(&script, &dir).unwrap();
        assert_eq!(
            embedder.embed(&[0.1; 1600]).unwrap(),
            vec![1600.0, 0.5, -1.0]
        );
        assert_eq!(
            embedder.embed(&[0.1; 2]).unwrap_err().to_string(),
            "too short"
        );
        assert!(embedder.embed(&[]).is_err());
        assert_eq!(embedder.embed(&[0.1; 16]).unwrap()[0], 16.0);
        drop(embedder);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
