//! Integration test for the public `Transcoder` API. Exercises the transcoder
//! through the shared, concurrency-safe fixture helper so tests that read
//! `test_transcode.mkv` never observe a partially written file.

mod common;

use anyhow::Result;

#[test]
fn test_remux() -> Result<()> {
    common::ensure_transcode_mkv()?;
    Ok(())
}