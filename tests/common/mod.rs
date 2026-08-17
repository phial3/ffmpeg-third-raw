// Each integration test is compiled as its own crate, and `common` is only
// included where it is used, so not every helper is referenced in every crate.
#![allow(dead_code)]

//! Shared helpers for generating test media fixtures.
//!
//! Integration tests run in parallel and share the `output/` directory, so a
//! test that reads a fixture produced by another test can fail if the producer
//! has not run yet. These helpers generate the required files on demand.
//! Creation is made concurrency-safe by writing to a temporary path and
//! atomically renaming it into place, so a reader never observes a partially
//! written file.
//!
//! This module only relies on the crate's public API, so it lives under
//! `tests/` rather than in `src/`.

use anyhow::Result;
use ffmpeg_third_raw::{AvFrameRef, Encoder, Muxer, Scaler, Transcoder, generate_test_frame};
use ffmpeg_sys_the_third::{AV_PROFILE_H264_MAIN, AVCodecID, AVPixelFormat};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Directory where generated media fixtures are stored.
pub const OUT: &str = "output";

/// Resolve a path under [`OUT`].
pub fn path(name: &str) -> std::path::PathBuf {
    Path::new(OUT).join(name)
}

/// Read a fixture under [`OUT`] into memory.
pub fn read_fixture(name: &str) -> Result<Vec<u8>> {
    Ok(std::fs::read(path(name))?)
}

/// Create the `output/` directory if it does not yet exist.
pub fn ensure_dir() -> Result<()> {
    std::fs::create_dir_all(OUT)?;
    Ok(())
}

/// Ensure an H.264 MP4 fixture exists at `output/test_muxer.mp4`.
pub fn ensure_muxer_mp4() -> Result<()> {
    ensure_dir()?;
    let final_path = path("test_muxer.mp4");
    if final_path.exists() {
        return Ok(());
    }
    write_atomically(&final_path, |tmp| {
        let (frame, encoder) = setup_encoder()?;
        let muxer = unsafe {
            Muxer::builder()
                .with_output_path(tmp, None)?
                .with_stream_encoder(&encoder)?
                .build()?
        };
        write_frames(muxer, encoder, &frame)?;
        Ok(())
    })
}

/// Ensure an MKV fixture exists at `output/test_transcode.mkv`.
pub fn ensure_transcode_mkv() -> Result<()> {
    ensure_muxer_mp4()?;
    let final_path = path("test_transcode.mkv");
    if final_path.exists() {
        return Ok(());
    }
    write_atomically(&final_path, |tmp| {
        let src = path("test_muxer.mp4");
        let mut transcoder = unsafe { Transcoder::new(src.to_str().unwrap(), tmp)? };
        let info = unsafe { transcoder.prepare()? };
        for c in info.streams {
            unsafe { transcoder.copy_stream(c)? };
        }
        unsafe { transcoder.run(None)? };
        Ok(())
    })
}

/// Ensure a PNG fixture exists at `output/test.png`.
pub fn ensure_png() -> Result<()> {
    ensure_dir()?;
    let final_path = path("test.png");
    if final_path.exists() {
        return Ok(());
    }
    write_atomically(&final_path, |tmp| {
        let frame = unsafe { generate_test_frame() };
        let mut encoder = unsafe {
            Encoder::new(AVCodecID::PNG)?
                .with_width(frame.width)
                .with_height(frame.height)
        };

        #[cfg(feature = "avcodec_version_greater_than_61_13")]
        let encoder = {
            let pix_fmts =
                unsafe { encoder.list_configs(ffmpeg_sys_the_third::AVCodecConfig::PIX_FORMAT)? };
            unsafe { encoder.with_pix_fmt(pix_fmts[0]) }
        };
        #[cfg(not(feature = "avcodec_version_greater_than_61_13"))]
        let encoder = unsafe { encoder.with_pix_fmt(AVPixelFormat::YUV420P) };

        let encoder = unsafe { encoder.open(None)? };
        encoder.save_picture(&frame, tmp)?;
        Ok(())
    })
}

/// Ensure a non-seekable MPEG-TS fixture exists at `output/test_custom_muxer_no_seek.ts`.
pub fn ensure_ts() -> Result<()> {
    ensure_dir()?;
    let final_path = path("test_custom_muxer_no_seek.ts");
    if final_path.exists() {
        return Ok(());
    }
    write_atomically(&final_path, |tmp| {
        let (frame, encoder) = setup_encoder()?;
        let fout = std::fs::File::create(tmp)?;
        let muxer = unsafe {
            Muxer::builder()
                .with_output_write(fout, Some("mpegts"))?
                .with_stream_encoder(&encoder)?
                .build()?
        };
        write_frames(muxer, encoder, &frame)?;
        Ok(())
    })
}

/// Run `f` writing to a temp file, then atomically rename it into place.
///
/// The temp file lives in a hidden `output/.tmp/` subdirectory so that:
///  - the file keeps its media extension (needed for ffmpeg to detect the
///    container), and
///  - concurrent `read_dir`-based tests never observe a partial file.
fn write_atomically(dest: &Path, f: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    let dir = dest.parent().unwrap_or(Path::new(OUT));
    let tmp_dir = dir.join(".tmp");
    std::fs::create_dir_all(&tmp_dir)?;
    // Use a unique temp name so concurrent generators of the same fixture never
    // overwrite each other's in-progress file; each one renames a complete file
    // into place atomically.
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let fname = dest.file_name().unwrap();
    let tmp = tmp_dir.join(format!("{n}_{}", fname.to_str().unwrap()));
    f(tmp.to_str().unwrap())?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

fn setup_encoder() -> Result<(AvFrameRef, Encoder)> {
    let mut scaler = Scaler::new();
    let frame = {
        let f = unsafe { generate_test_frame() };
        scaler.process_frame(
            &f,
            f.width as u16,
            f.height as u16,
            AVPixelFormat::YUV420P,
        )?
    };
    let encoder = unsafe {
        Encoder::new(AVCodecID::H264)?
            .with_width(frame.width)
            .with_height(frame.height)
            .with_pix_fmt(AVPixelFormat::YUV420P)
            .with_bitrate(1_000_000)
            .with_framerate(30.0)?
            .with_profile(AV_PROFILE_H264_MAIN)
            .with_level(42)
            .open(None)?
    };
    Ok((frame, encoder))
}

fn write_frames(mut muxer: Muxer, mut encoder: Encoder, frame: &AvFrameRef) -> Result<()> {
    unsafe {
        muxer.open(None)?;
        for (pts, _z) in (0..90).enumerate() {
            (*frame.ptr()).pts = pts as i64;
            for pkt in encoder.encode_frame(Some(frame))? {
                muxer.write_packet(&pkt)?;
            }
        }
        for f_pk in encoder.encode_frame(None)? {
            muxer.write_packet(&f_pk)?;
        }
        muxer.close()?;
    }
    Ok(())
}