//! Codec matrix: exercise the public `Encoder` and `Decoder` across many real
//! containerized codecs in one self-contained round-trip.
//!
//! For each codec we 1) encode synthetic frames, 2) mux them into a Matroska
//! container, 3) demux + decode them back, and 4) assert that real frames came
//! out the far end. This proves both directions of the encode/decode pipeline
//! for each format instead of trusting a single PNG.

mod common;

use anyhow::Result;
use ffmpeg_sys_the_third::{
    AVChannelLayout, AVCodecID, AVPixelFormat, AVSampleFormat, av_channel_layout_default,
    av_frame_alloc, av_frame_get_buffer,
};
use ffmpeg_third_raw::{
    AvFrameRef, Decoder, Demuxer, Encoder, Muxer, Scaler, StreamType, generate_test_frame,
};

/// Matroska container used for every round-trip; it accepts all codecs below.
const CONTAINER: &str = "matroska";

/// `AV_CODEC_FLAG_GLOBAL_HEADER` is `(1 << 22)`. FFmpeg's C macros aren't
/// exposed by the bindings, so we OR the stable bit on the codec context.
const AV_CODEC_FLAG_GLOBAL_HEADER: i32 = 1 << 22;

/// Some containers (Matroska/WebM/MP4/FLV) embed a single global header
/// (SPS/PPS, AudioSpecificConfig, OpusHead, ...) in the stream's `extradata`,
/// which must exist before `avformat_write_header` runs. The flag makes the
/// encoder emit that header into `extradata` instead of scattering it across
/// every keyframe packet, so the container can serialize it up front.
unsafe fn with_global_header(encoder: Encoder) -> Encoder {
    unsafe {
        encoder.with_options(|c| {
            (*c).flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
        })
    }
}

/// Build a 1024x1024 YUV420P frame (most video encoders reject RGB24).
fn yuv_frame() -> Result<AvFrameRef> {
    let mut scaler = Scaler::new();
    let base = unsafe { generate_test_frame() };
    scaler.process_frame(
        &base,
        base.width as u16,
        base.height as u16,
        AVPixelFormat::YUV420P,
    )
}

/// Build a synthetic audio frame in the given sample format.
unsafe fn make_audio_frame(
    fmt: AVSampleFormat,
    rate: i32,
    channels: i32,
    samples: i32,
) -> AvFrameRef {
    unsafe {
        let frame = av_frame_alloc();
        (*frame).format = fmt.0;
        (*frame).sample_rate = rate;
        (*frame).nb_samples = samples;
        (*frame).ch_layout = AVChannelLayout::empty();
        av_channel_layout_default(&mut (*frame).ch_layout, channels);
        av_frame_get_buffer(frame, 1);
        AvFrameRef::new(frame)
    }
}

/// Open a file, decode every packet (+ flush), and return how many frames.
fn decode_all(path: &str, audio: bool) -> Result<usize> {
    decode_all_opts(path, audio, None)
}

/// Same as [`decode_all`], plus `opts` forwarded to the decoder's `avcodec_open2`.
fn decode_all_opts(
    path: &str,
    audio: bool,
    opts: Option<std::collections::HashMap<String, String>>,
) -> Result<usize> {
    use anyhow::Context as _;
    let mut mux = Demuxer::new(path).with_context(|| format!("open {path}"))?;
    let info = unsafe { mux.probe_input() }.with_context(|| format!("probe {path}"))?;
    let stream = if audio {
        info.best_audio()
            .ok_or_else(|| anyhow::anyhow!("no audio stream in {path}"))?
    } else {
        info.best_video()
            .ok_or_else(|| anyhow::anyhow!("no video stream in {path}"))?
    };

    let mut decoder = Decoder::new();
    decoder.setup_decoder(stream, opts)?;

    let mut n = 0usize;
    unsafe {
        loop {
            let (pkt, _) = mux
                .get_packet()
                .with_context(|| format!("read pkt {path}"))?;
            match pkt {
                Some(pkt) => n += decoder.decode_pkt(Some(&pkt))?.len(),
                None => {
                    n += decoder.decode_pkt(None)?.len(); // flush delayed frames
                    break;
                }
            }
        }
    }
    Ok(n)
}

/// Video round-trip: encode `frames` YUV frames, mux, decode, assert output.
fn video_roundtrip(name: &str, codec: AVCodecID, frames: i32) -> Result<()> {
    let dest = common::path(&format!("codec_video_{name}.mkv"));
    common::write_atomically(&dest, |tmp| {
        let frame = yuv_frame()?;
        // MJPEG's encoder/decoder treat non-full-range 4:2:0 as "unofficial".
        let enc_opts = if name == "mjpeg" {
            Some(std::collections::HashMap::from([(
                "strict".to_string(),
                "unofficial".to_string(),
            )]))
        } else {
            None
        };
        let encoder = unsafe {
            with_global_header(
                Encoder::new(codec)?
                    .with_width(frame.width)
                    .with_height(frame.height)
                    .with_pix_fmt(AVPixelFormat::YUV420P)
                    .with_bitrate(1_000_000)
                    .with_framerate(30.0)?,
            )
            .open(enc_opts)?
        };

        let mut muxer = unsafe {
            Muxer::builder()
                .with_output_path(tmp, Some(CONTAINER))?
                .with_stream_encoder(&encoder)?
                .build()?
        };

        let mut encoder = encoder;
        use anyhow::Context as _;
        unsafe {
            muxer.open(None).context("mux.open")?;
            for pts in 0..frames {
                (*frame.ptr()).pts = pts as i64;
                for pkt in encoder
                    .encode_frame(Some(&frame))
                    .with_context(|| format!("encode pkt {pts}"))?
                {
                    muxer
                        .write_packet(&pkt)
                        .with_context(|| format!("mux.write pkt {pts}"))?;
                }
            }
            for pkt in encoder.encode_frame(None).context("encode flush")? {
                muxer.write_packet(&pkt).context("mux.write flush")?;
            }
            muxer.close().context("mux.close")?;
        }
        Ok(())
    })?;

    // MJPEG-streamed-in-Matroska is stored with limited-range YUV, which FFmpeg
    // flags at the "unofficial" compliance level; relax it so the decoder runs.
    let opts = if name == "mjpeg" {
        Some(std::collections::HashMap::from([(
            "strict".to_string(),
            "unofficial".to_string(),
        )]))
    } else {
        None
    };
    let decoded = decode_all_opts(dest.to_str().unwrap(), false, opts)?;
    // Codec delay may hold back a few frames; require the overwhelming majority.
    assert!(
        decoded + 4 >= frames as usize,
        "{name}: decoded {decoded} frames, expected ~{frames}"
    );
    println!("video {name}: encoded={frames} decoded={decoded}");
    Ok(())
}

/// Audio round-trip: encode `chunks` blocks of audio, mux, decode, assert.
fn audio_roundtrip(name: &str, codec: AVCodecID) -> Result<()> {
    const RATE: i32 = 48_000;
    const CHANNELS: i32 = 2;
    let chunks = 20;

    // Sample format is codec-specific: AAC/Opus take planar float, FLAC/PCM
    // want packed s16, MP2 planar s16. AAC caps frames at 1024 samples, Opus
    // wants a 20ms (960) frame at 48kHz.
    let (fmt, chunk) = match codec {
        AVCodecID::AAC => (AVSampleFormat::FLTP, 1024),
        AVCodecID::OPUS => (AVSampleFormat::FLT, 960),
        AVCodecID::FLAC => (AVSampleFormat::S16, 4608),
        AVCodecID::MP2 => (AVSampleFormat::S16, 1152),
        _ => (AVSampleFormat::S16, 2048),
    };

    let dest = common::path(&format!("codec_audio_{name}.mkv"));
    common::write_atomically(&dest, |tmp| {
        let encoder = unsafe {
            with_global_header(
                Encoder::new(codec)?
                    .with_sample_rate(RATE)?
                    .with_default_channel_layout(CHANNELS)
                    .with_sample_format(fmt)
                    .with_bitrate(128_000),
            )
            .open(None)?
        };

        let mut muxer = unsafe {
            Muxer::builder()
                .with_output_path(tmp, Some(CONTAINER))?
                .with_stream_encoder(&encoder)?
                .build()?
        };

        let mut encoder = encoder;
        let mut pts = 0i64;
        use anyhow::Context as _;
        unsafe {
            muxer.open(None).context("mux.open")?;
            for _ in 0..chunks {
                let f = make_audio_frame(fmt, RATE, CHANNELS, chunk);
                (*f.ptr()).pts = pts;
                pts += chunk as i64;
                for pkt in encoder.encode_frame(Some(&f)).context("audio encode")? {
                    muxer.write_packet(&pkt).context("audio mux.write")?;
                }
            }
            for pkt in encoder.encode_frame(None).context("audio encode flush")? {
                muxer.write_packet(&pkt).context("audio mux.write flush")?;
            }
            muxer.close().context("mux.close")?;
        }
        Ok(())
    })?;

    let decoded = decode_all(dest.to_str().unwrap(), true)?;
    assert!(decoded > 0, "{name}: decoded no audio frames");
    println!("audio {name}: chunks={chunks} decoded={decoded}");
    Ok(())
}

#[test]
fn video_codecs_encode_decode_roundtrip() -> Result<()> {
    for (name, codec) in [
        ("h264", AVCodecID::H264),
        ("mpeg2video", AVCodecID::MPEG2VIDEO),
        ("mpeg4", AVCodecID::MPEG4),
        ("mjpeg", AVCodecID::MJPEG),
        ("vp8", AVCodecID::VP8),
    ] {
        video_roundtrip(name, codec, 30)?;
    }
    Ok(())
}

#[test]
fn audio_codecs_encode_decode_roundtrip() -> Result<()> {
    for (name, codec) in [
        ("aac", AVCodecID::AAC),
        ("flac", AVCodecID::FLAC),
        ("mp2", AVCodecID::MP2),
        ("pcm_s16le", AVCodecID::PCM_S16LE),
        ("opus", AVCodecID::OPUS),
    ] {
        audio_roundtrip(name, codec)?;
    }
    Ok(())
}

/// Open a real-world file and fully decode every stream (video + audio),
/// printing per-stream frame counts.
#[test]
fn decode_real_file_all_streams() -> Result<()> {
    use anyhow::Context as _;
    let path = std::env::var("TEST_MEDIA").unwrap_or_else(|_| "/tmp/person.mp4".to_string());
    eprintln!("== full decode: {path} ==");

    let mut mux = Demuxer::new(path.as_str()).context("open")?;
    let info = unsafe { mux.probe_input() }.context("probe")?;
    eprintln!("format:   {}", info.format);
    eprintln!("duration: {:.2}s", info.duration);

    // Register a decoder for every stream so `decode_pkt` routes each packet
    // to its matching codec (by stream index).
    let mut decoder = Decoder::new();
    for st in &info.streams {
        decoder.setup_decoder(st, None)?;
        let kind = match st.stream_type {
            StreamType::Video => format!("video {}x{}", st.width, st.height),
            StreamType::Audio => format!("audio {}Hz {}ch", st.sample_rate, st.channels),
            StreamType::Subtitle => "subtitle".to_string(),
            _ => "other".to_string(),
        };
        eprintln!("stream[{}] {:?} codec_id={}", st.index, kind, st.codec);
    }

    let mut counts: std::collections::HashMap<i32, u64> = std::collections::HashMap::new();
    unsafe {
        loop {
            let (pkt, _) = mux
                .get_packet()
                .with_context(|| format!("read pkt {path}"))?;
            match pkt {
                Some(pkt) => {
                    for (_, idx) in decoder.decode_pkt(Some(&pkt)).context("decode pkt")? {
                        *counts.entry(idx).or_insert(0) += 1;
                    }
                }
                None => {
                    // Flush delayed/queued frames at end-of-stream.
                    for (_, idx) in decoder.decode_pkt(None).context("decode flush")? {
                        *counts.entry(idx).or_insert(0) += 1;
                    }
                    break;
                }
            }
        }
    }

    for st in &info.streams {
        eprintln!(
            "stream[{}] decoded {} frames",
            st.index,
            counts.get(&(st.index as i32)).copied().unwrap_or(0)
        );
    }
    Ok(())
}
