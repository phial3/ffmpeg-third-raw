//! Integration test for the public `Transcoder` API.
//!
//! Uses the shared, concurrency-safe fixture helpers so tests never observe a
//! partially written file, and asserts that every output we produce is a
//! well-formed container by re-demuxing it.

mod common;

use anyhow::Result;
use ffmpeg_third_raw::{Demuxer, Transcoder};
use std::collections::HashMap;

/// Ensure `output/test_transcode.mkv` exists and is a demuxable file.
#[test]
fn test_remux_mkv_is_demuxable() -> Result<()> {
    common::ensure_transcode_mkv()?;

    // The remuxed container must be readable and expose at least one stream.
    let mut demuxer = Demuxer::new(common::path("test_transcode.mkv").to_str().unwrap())?;
    let info = unsafe { demuxer.probe_input()? };
    assert!(!info.streams.is_empty(), "mkv should contain streams");
    Ok(())
}

/// Transcode with explicit mux options (`run(Some(...))`).
#[test]
fn test_run_with_mux_options_writes_demuxable_output() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let out = common::path("test_transcode_opts.mkv");
    // Generate into this path if it does not already exist (concurrency-safe).
    common::write_atomically(&out, |tmp| {
        let src = common::path("test_muxer.mp4");
        let mut transcoder = unsafe { Transcoder::new(src.to_str().unwrap(), tmp)? };
        let info = unsafe { transcoder.prepare()? };
        for c in info.streams {
            unsafe { transcoder.copy_stream(c)? };
        }
        // Exercise the `Some(options)` branch of `run` with an empty set.
        unsafe { transcoder.run(Some(HashMap::new())) }
    })?;

    let mut demuxer = Demuxer::new(out.to_str().unwrap())?;
    let info = unsafe { demuxer.probe_input()? };
    assert!(!info.streams.is_empty());
    Ok(())
}

/// Missing input must surface as an error rather than panic.
#[test]
fn test_missing_input_errors() -> Result<()> {
    let mut transcoder = unsafe {
        Transcoder::new(
            common::path("does_not_exist_input.mp4").to_str().unwrap(),
            common::path("test_transcode_missing.mkv").to_str().unwrap(),
        )?
    };
    let r = unsafe { transcoder.prepare() };
    assert!(r.is_err());
    Ok(())
}
