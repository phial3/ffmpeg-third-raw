//! Integration tests for the public `Demuxer` API, driven by shared fixtures
//! generated on demand via `common`.

mod common;

use anyhow::{Result, bail};
use ffmpeg_third_raw::{Demuxer, StreamGroupType, StreamType};
use std::collections::HashMap;
use std::fs::File;
use std::io::Cursor;

#[cfg(feature = "avformat_version_greater_than_60_19")]
#[ignore]
#[test]
fn test_stream_groups() -> Result<()> {
    unsafe {
        let mut demux =
            Demuxer::new("https://trac.ffmpeg.org/raw-attachment/ticket/11170/IMG_4765.HEIC")?;
        let probe = demux.probe_input()?;
        assert_eq!(3, probe.streams.len());
        assert_eq!(0, probe.groups.len());
        assert!(matches!(
            probe.groups[0].group_type,
            StreamGroupType::TileGrid { .. }
        ));
    }
    Ok(())
}

/// Test for leaking file handles.
///
/// This lowers the process-wide `NOFILE` rlimit, so it must not run in
/// parallel with other tests in the same process; otherwise it starves them
/// of file descriptors. Run it explicitly with `cargo test -- --ignored`.
#[cfg(not(target_os = "windows"))]
#[test]
#[ignore]
fn probe_lots() -> Result<()> {
    rlimit::setrlimit(rlimit::Resource::NOFILE, 64, 128)?;

    common::ensure_png()?;
    let nof_limit = rlimit::Resource::NOFILE.get_hard()?;
    for n in 0..nof_limit {
        let mut demux = Demuxer::new(common::path("test.png").to_str().unwrap())?;
        demux.set_format("image2");
        unsafe {
            if let Err(e) = demux.probe_input() {
                bail!("Failed on {}: {}", n, e);
            }
        }
    }
    Ok(())
}

/// Test custom IO probe with PNG image data
#[test]
fn custom_io_probe_png() -> Result<()> {
    common::ensure_png()?;
    let data = common::read_fixture("test.png")?;
    let reader = Cursor::new(data);

    let mut demux = Demuxer::new_custom_io(reader, None)?;
    demux.set_format("image2pipe");
    let probe = unsafe { demux.probe_input()? };

    assert_eq!(1, probe.streams.len());
    assert_eq!(StreamType::Video, probe.streams[0].stream_type);
    Ok(())
}

/// Test custom IO probe with video file
#[test]
fn custom_io_probe_video() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let data = common::read_fixture("test_muxer.mp4")?;
    let reader = Cursor::new(data);

    let mut demux = Demuxer::new_custom_io(reader, None)?;
    let probe = unsafe { demux.probe_input()? };

    assert!(!probe.streams.is_empty());
    assert!(
        probe
            .streams
            .iter()
            .any(|s| s.stream_type == StreamType::Video)
    );
    assert_eq!("mov,mp4,m4a,3gp,3g2,mj2", probe.format);
    Ok(())
}

/// Test custom IO with URL hint for format detection
#[test]
fn custom_io_with_url_hint() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let data = common::read_fixture("test_muxer.mp4")?;
    let reader = Cursor::new(data);

    let mut demux = Demuxer::new_custom_io(reader, Some("test.mp4".to_string()))?;
    let probe = unsafe { demux.probe_input()? };

    assert!(!probe.streams.is_empty());
    assert_eq!("mov,mp4,m4a,3gp,3g2,mj2", probe.format);
    Ok(())
}

/// Test custom IO with explicit format hint
#[test]
fn custom_io_with_format_hint() -> Result<()> {
    common::ensure_png()?;
    let data = common::read_fixture("test.png")?;
    let reader = Cursor::new(data);

    let mut demux = Demuxer::new_custom_io(reader, None)?.with_format("image2pipe");
    let probe = unsafe { demux.probe_input()? };

    assert_eq!(1, probe.streams.len());
    assert_eq!("image2pipe", probe.format);
    Ok(())
}

/// Test custom IO with custom buffer size
#[test]
fn custom_io_with_buffer_size() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let data = common::read_fixture("test_muxer.mp4")?;
    let reader = Cursor::new(data);

    let mut demux = Demuxer::new_custom_io(reader, None)?.with_buffer_size(32 * 1024);
    let probe = unsafe { demux.probe_input()? };

    assert!(!probe.streams.is_empty());
    Ok(())
}

/// Test custom IO read packets from video file
#[test]
fn custom_io_read_packets() -> Result<()> {
    common::ensure_transcode_mkv()?;
    let data = common::read_fixture("test_transcode.mkv")?;
    let reader = Cursor::new(data);

    let mut demux = Demuxer::new_custom_io(reader, None)?;
    let probe = unsafe { demux.probe_input()? };
    assert!(!probe.streams.is_empty());

    // Read all packets until EOF
    let mut packet_count = 0;
    loop {
        let (pkt, stream) = unsafe { demux.get_packet()? };
        if pkt.is_none() {
            break;
        }
        assert!(!stream.is_null());
        packet_count += 1;
    }
    assert!(packet_count > 0, "Expected to read at least one packet");
    Ok(())
}

/// Test custom IO with MKV container
#[test]
fn custom_io_probe_mkv() -> Result<()> {
    common::ensure_transcode_mkv()?;
    let data = common::read_fixture("test_transcode.mkv")?;
    let reader = Cursor::new(data);

    let mut demux = Demuxer::new_custom_io(reader, None)?;
    let probe = unsafe { demux.probe_input()? };

    assert!(!probe.streams.is_empty());
    assert!(probe.format.contains("matroska"));
    Ok(())
}

/// Test custom IO file handle leak (similar to probe_lots but for custom IO).
///
/// Lowers the process-wide `NOFILE` rlimit; see `probe_lots`. Conventional
/// leak test run via `cargo test -- --ignored`.
#[cfg(not(target_os = "windows"))]
#[test]
#[ignore]
fn custom_io_probe_lots() -> Result<()> {
    rlimit::setrlimit(rlimit::Resource::NOFILE, 64, 128)?;

    common::ensure_muxer_mp4()?;
    // Read file data once
    let data = common::read_fixture("test_muxer.mp4")?;

    let nof_limit = rlimit::Resource::NOFILE.get_hard()?;
    for n in 0..nof_limit {
        let reader = Cursor::new(data.clone());
        let mut demux = Demuxer::new_custom_io(reader, None)?;
        unsafe {
            if let Err(e) = demux.probe_input() {
                bail!("Failed on {}: {}", n, e);
            }
        }
    }
    Ok(())
}

/// Test custom IO with File directly (not Cursor)
#[test]
fn custom_io_with_file_reader() -> Result<()> {
    common::ensure_transcode_mkv()?;
    let file = File::open(common::path("test_transcode.mkv"))?;

    let mut demux = Demuxer::new_custom_io(file, Some("test.mp4".to_string()))?;
    let probe = unsafe { demux.probe_input()? };

    assert!(!probe.streams.is_empty());
    assert!(
        probe
            .streams
            .iter()
            .any(|s| s.stream_type == StreamType::Video)
    );
    Ok(())
}

/// Test custom IO read packets with File reader
#[test]
fn custom_io_read_packets_file_reader() -> Result<()> {
    common::ensure_transcode_mkv()?;
    let file = File::open(common::path("test_transcode.mkv"))?;

    let mut demux = Demuxer::new_custom_io(file, None)?;
    let _probe = unsafe { demux.probe_input()? };

    let mut packet_count = 0;
    loop {
        let (pkt, _) = unsafe { demux.get_packet()? };
        if pkt.is_none() {
            break;
        }
        packet_count += 1;
    }
    assert!(packet_count > 0, "Expected to read at least one packet");
    Ok(())
}

/// Test custom IO with MPEG-TS container
#[test]
fn custom_io_probe_ts() -> Result<()> {
    common::ensure_ts()?;
    let data = common::read_fixture("test_custom_muxer_no_seek.ts")?;
    let reader = Cursor::new(data);

    let mut demux = Demuxer::new_custom_io(reader, None)?;
    let probe = unsafe { demux.probe_input()? };

    assert!(!probe.streams.is_empty());
    assert!(probe.format.contains("mpegts"));
    Ok(())
}

/// File-path input: read all packets through `Demuxer::new` until EOF.
#[test]
fn file_path_read_packets() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let mut demux = Demuxer::new(common::path("test_muxer.mp4").to_str().unwrap())?;
    let probe = unsafe { demux.probe_input()? };
    assert!(!probe.streams.is_empty());

    let mut packet_count = 0;
    loop {
        let (pkt, _stream) = unsafe { demux.get_packet()? };
        if pkt.is_none() {
            break;
        }
        packet_count += 1;
    }
    assert!(
        packet_count > 0,
        "Expected at least one packet from file input"
    );
    Ok(())
}

/// Custom IO demuxer: after probing, set/clear `AVFormatContext` options.
#[test]
fn set_opt_roundtrip() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let data = common::read_fixture("test_muxer.mp4")?;
    let reader = Cursor::new(data);
    let mut demux = Demuxer::new_custom_io(reader, None)?;
    unsafe { demux.probe_input()? };

    // A valid demuxer context option is accepted.
    let mut ok = HashMap::new();
    ok.insert("probesize".to_string(), "8192".to_string());
    demux.set_opt(ok)?;

    // An unknown option must be rejected.
    let mut bad = HashMap::new();
    bad.insert("not_a_real_option".to_string(), "1".to_string());
    assert!(demux.set_opt(bad).is_err());
    Ok(())
}

/// `Demuxer::get_stream` returns a valid `AVStream` for valid indices and
/// rejects out-of-range indices cleanly.
#[test]
fn get_stream_resolves_and_validates_index() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let mut demux = Demuxer::new(common::path("test_muxer.mp4").to_str().unwrap())?;
    let probe = unsafe { demux.probe_input()? };
    assert!(!probe.streams.is_empty());

    for s in &probe.streams {
        let stream = unsafe { demux.get_stream(s.index)? };
        assert!(!stream.is_null());
    }
    // Out-of-range index is a clean error rather than an out-of-bounds read.
    assert!(unsafe { demux.get_stream(usize::MAX) }.is_err());
    Ok(())
}

/// The mutable `set_buffer_size` setter must be honored when opening custom IO.
#[test]
fn mutable_set_buffer_size() -> Result<()> {
    common::ensure_muxer_mp4()?;
    let data = common::read_fixture("test_muxer.mp4")?;
    let reader = Cursor::new(data);
    let mut demux = Demuxer::new_custom_io(reader, None)?;
    demux.set_buffer_size(256 * 1024);
    let probe = unsafe { demux.probe_input()? };
    assert!(!probe.streams.is_empty());
    Ok(())
}

/// `Demuxer::context` must be null before probing and non-null afterwards.
#[test]
fn demuxer_context_lifecycle() -> Result<()> {
    common::ensure_png()?;
    let mut demux = Demuxer::new(common::path("test.png").to_str().unwrap())?;
    demux.set_format("image2");
    assert!(demux.context().is_null());
    unsafe { demux.probe_input()? };
    assert!(!demux.context().is_null());
    Ok(())
}

/// Probing an already-open demuxer is a clean error.
#[test]
fn probe_twice_is_error() -> Result<()> {
    common::ensure_png()?;
    let mut demux = Demuxer::new(common::path("test.png").to_str().unwrap())?;
    demux.set_format("image2");
    unsafe { demux.probe_input()? };
    assert!(unsafe { demux.probe_input() }.is_err());
    Ok(())
}
