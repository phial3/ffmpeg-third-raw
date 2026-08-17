//! Integration tests for the public `Muxer` API: direct stream copying, custom
//! output options, format hints and error paths, driven by shared fixtures.
//!
//! Every output written here uses a fixture name unique to that test, so a
//! concurrent reader (e.g. the `decode_files` test) never races with this test.

mod common;

use anyhow::Result;
use ffmpeg_third_raw::{AvFrameRef, Demuxer, Encoder, Muxer, StreamType};
use std::collections::HashMap;
use std::path::Path;

/// Encode the shared test frames and write them to an already-opened muxer.
///
/// Unlike `common::write_frames`, this takes the muxer/encoder by reference so
/// a test can control `Muxer::open` (options) and reuse the same instances for
/// a re-init.
unsafe fn emit_frames(muxer: &mut Muxer, encoder: &mut Encoder, frame: &AvFrameRef) -> Result<()> {
    for pts in 0..30i64 {
        unsafe { (*frame.ptr()).pts = pts };
        for pkt in encoder.encode_frame(Some(frame))? {
            muxer.write_packet(&pkt)?;
        }
    }
    for pkt in encoder.encode_frame(None)? {
        muxer.write_packet(&pkt)?;
    }
    Ok(())
}

/// Probe a file on disk and return the demuxer-reported container format.
fn probe_format(path: &Path) -> Result<String> {
    let mut demux = Demuxer::new(path.to_str().unwrap())?;
    let probe = unsafe { demux.probe_input()? };
    Ok(probe.format)
}

/// Remux an existing MP4 by copying its stream(s) directly through the public
/// [`MuxerBuilder::with_copy_stream`] / [`Demuxer::get_stream`] APIs.
#[test]
fn muxer_remux_via_copy_stream() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let src = common::path("test_muxer.mp4");
    let dst = common::path("test_muxer_remux.mp4");

    let mut demux = Demuxer::new(src.to_str().unwrap())?;
    let probe = unsafe { demux.probe_input()? };
    assert!(!probe.streams.is_empty());

    let mut builder = unsafe { Muxer::builder().with_output_path(dst.to_str().unwrap(), None)? };
    for s in &probe.streams {
        let stream = unsafe { demux.get_stream(s.index)? };
        builder = unsafe { builder.with_copy_stream(stream)? };
    }
    let mut muxer = builder.build()?;

    unsafe {
        muxer.open(None)?;
        loop {
            let (pkt, _stream) = demux.get_packet()?;
            let Some(pkt) = pkt else { break };
            muxer.write_packet(&pkt)?;
        }
        muxer.close()?;
    }

    // The copy preserves the source stream layout; re-demux and sanity check
    // that we still see the expected video stream.
    let mut verify = Demuxer::new(dst.to_str().unwrap())?;
    let probe2 = unsafe { verify.probe_input()? };
    assert!(
        probe2
            .streams
            .iter()
            .any(|s| s.stream_type == StreamType::Video)
    );
    Ok(())
}

/// [`Muxer::open`] must accept custom private-data options on the output.
#[test]
fn muxer_open_with_priv_options() -> Result<()> {
    let dst = common::path("test_muxer_opts.mp4");
    let (frame, mut encoder) = common::setup_encoder()?;
    let mut muxer = unsafe {
        Muxer::builder()
            .with_output_path(dst.to_str().unwrap(), None)?
            .with_stream_encoder(&encoder)?
            .build()?
    };

    let mut options = HashMap::new();
    options.insert("brand".to_string(), "mp42".to_string());
    unsafe {
        muxer.open(Some(options))?;
        emit_frames(&mut muxer, &mut encoder, &frame)?;
        muxer.close()?;
    }

    // A file produced with custom priv options must still demux with content.
    let format = probe_format(&dst)?;
    assert!(format.contains("mp4"), "got {}", format);
    Ok(())
}

/// [`Muxer::open`] must surface an error for unknown private-data options.
#[test]
fn muxer_open_rejects_unknown_option() -> Result<()> {
    let dst = common::path("test_muxer_bad_opts.mp4");
    let (_frame, encoder) = common::setup_encoder()?;
    let encode_ref = &encoder;
    let mut muxer = unsafe {
        Muxer::builder()
            .with_output_path(dst.to_str().unwrap(), None)?
            .with_stream_encoder(encode_ref)?
            .build()?
    };

    let mut options = HashMap::new();
    options.insert("definitely_not_a_real_option".to_string(), "1".to_string());
    assert!(unsafe { muxer.open(Some(options)) }.is_err());

    // A no-op / empty options map must still open cleanly and produce a file.
    let mut ok = unsafe {
        Muxer::builder()
            .with_output_path(dst.to_str().unwrap(), None)?
            .with_stream_encoder(encode_ref)?
            .build()?
    };
    unsafe { ok.open(Some(HashMap::new()))? };
    drop(ok);

    assert!(dst.exists());
    Ok(())
}

/// [`MuxerBuilder::with_custom_options`] lets callers tweak the underlying
/// `AVFormatContext` before it is opened.
#[test]
fn muxer_with_custom_options() -> Result<()> {
    let dst = common::path("test_muxer_custom_options.mp4");
    let (frame, encoder) = common::setup_encoder()?;
    let mut callback_called = false;
    let muxer = unsafe {
        Muxer::builder()
            .with_output_path(dst.to_str().unwrap(), None)?
            .with_stream_encoder(&encoder)?
            .with_custom_options(|ctx| {
                // Prove the callback observes the real format context.
                callback_called = !ctx.is_null();
            })
            .build()?
    };
    assert!(callback_called, "with_custom_options callback did not run");
    common::write_frames(muxer, encoder, &frame)?;

    let format = probe_format(&dst)?;
    assert!(format.contains("mp4"), "got {}", format);
    Ok(())
}

/// Re-initialize a muxer to a different container target by switching URL *and*
/// format hint (covers [`Muxer::set_format`], [`Muxer::init`] and
/// [`Muxer::add_stream_encoder`] after [`Muxer::close`]).
#[test]
fn muxer_set_format_remux() -> Result<()> {
    let first = common::path("test_muxer_reinit_mp4.mp4");
    let second = common::path("test_muxer_reinit_2.mp4");
    let (frame, mut encoder) = common::setup_encoder()?;

    let mut muxer = unsafe {
        Muxer::builder()
            .with_output_path(first.to_str().unwrap(), None)?
            .with_stream_encoder(&encoder)?
            .build()?
    };
    unsafe {
        muxer.open(None)?;
        emit_frames(&mut muxer, &mut encoder, &frame)?;
        muxer.close()?;
    }
    let first_format = probe_format(&first)?;
    assert!(first_format.contains("mp4"), "got {}", first_format);

    // Re-open the same muxer against a fresh target with an explicit format,
    // using a fresh encoder so its coded stream is written for the new output.
    let (frame2, mut encoder2) = common::setup_encoder()?;
    muxer.set_url(Some(second.to_string_lossy().to_string()))?;
    muxer.set_format(Some("mp4".to_string()))?;
    unsafe {
        muxer.init()?;
        muxer.add_stream_encoder(&encoder2)?;
        muxer.open(None)?;
        emit_frames(&mut muxer, &mut encoder2, &frame2)?;
        muxer.close()?;
    }

    let second_format = probe_format(&second)?;
    assert!(second_format.contains("mp4"), "got {}", second_format);
    Ok(())
}

/// [`Muxer::context`] must be null before open and non-null once opened.
#[test]
fn muxer_context_lifecycle() -> Result<()> {
    let dst = common::path("test_muxer_context.mp4");
    let (_frame, encoder) = common::setup_encoder()?;
    let mut muxer = unsafe {
        Muxer::builder()
            .with_output_path(dst.to_str().unwrap(), None)?
            .with_stream_encoder(&encoder)?
            .build()?
    };
    // Not yet opened: no live context.
    assert!(muxer.context().is_null());
    unsafe { muxer.open(None)? };
    // Opened: the underlying AVFormatContext must be observable.
    assert!(!muxer.context().is_null());
    unsafe { muxer.close()? };
    // After close the context is released.
    assert!(muxer.context().is_null());
    Ok(())
}

/// [`Muxer::write_packet`] before the output is opened must be a clean error.
#[test]
fn muxer_write_packet_before_open_is_error() -> Result<()> {
    let dst = common::path("test_muxer_write_before_open.mp4");
    let (_frame, encoder) = common::setup_encoder()?;

    // Build a muxer but never call `open`.
    let mut unopened = unsafe {
        Muxer::builder()
            .with_output_path(dst.to_str().unwrap(), None)?
            .with_stream_encoder(&encoder)?
            .build()?
    };

    // Grab a real packet from a demuxer so we exercise the null-context error.
    common::ensure_muxer_mp4()?;
    let mut demux = Demuxer::new(common::path("test_muxer.mp4").to_str().unwrap())?;
    let _probe = unsafe { demux.probe_input()? };
    let pkt = match unsafe { demux.get_packet()? } {
        (Some(pkt), _) => pkt,
        (None, _) => anyhow::bail!("expected at least one packet from fixture"),
    };

    // Writing to an unopened muxer must report an error, not panic/UB.
    assert!(unopened.write_packet(&pkt).is_err());
    Ok(())
}

/// Re-mux via the mut method [`Muxer::add_copy_stream`] directly (not just the
/// builder), then confirm packets can be written and the output is readable.
#[test]
fn muxer_add_copy_stream_mut_method() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let src = common::path("test_muxer.mp4");
    let dst = common::path("test_muxer_add_copy_stream.mp4");

    let mut demux = Demuxer::new(src.to_str().unwrap())?;
    let probe = unsafe { demux.probe_input()? };

    let mut muxer = unsafe {
        Muxer::builder()
            .with_output_path(dst.to_str().unwrap(), None)?
            .build()?
    };
    for s in &probe.streams {
        let stream = unsafe { demux.get_stream(s.index)? };
        unsafe { muxer.add_copy_stream(stream)? };
    }

    unsafe {
        muxer.open(None)?;
        loop {
            let (pkt, _stream) = demux.get_packet()?;
            let Some(pkt) = pkt else { break };
            muxer.write_packet(&pkt)?;
        }
        muxer.close()?;
    }

    let mut verify = Demuxer::new(dst.to_str().unwrap())?;
    let probe2 = unsafe { verify.probe_input()? };
    assert!(
        probe2
            .streams
            .iter()
            .any(|s| s.stream_type == StreamType::Video)
    );
    Ok(())
}

/// Error paths that must surface cleanly instead of panicking or UB.
#[test]
fn muxer_error_paths() -> Result<()> {
    // A builder whose context was never allocated cannot build.
    assert!(Muxer::builder().build().is_err());

    // Set-url / set-format must be rejected once the muxer is open.
    let dst = common::path("test_muxer_errors.mp4");
    let (_frame, encoder) = common::setup_encoder()?;
    let mut muxer = unsafe {
        Muxer::builder()
            .with_output_path(dst.to_str().unwrap(), None)?
            .with_stream_encoder(&encoder)?
            .build()?
    };
    unsafe { muxer.open(None)? };
    assert!(muxer.set_url(Some("x".to_string())).is_err());
    assert!(muxer.set_format(Some("matroska".to_string())).is_err());
    // Opening an already-open muxer is an error.
    assert!(unsafe { muxer.open(None) }.is_err());
    unsafe { muxer.close() }?;
    Ok(())
}
