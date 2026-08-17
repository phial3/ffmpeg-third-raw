//! End-to-end chain test: Encoder -> Demuxer -> Decoder -> Filter -> Encoder.
//!
//! Verifies that the public `Filter` type interoperates with the encoder and
//! decoder layers on a real, self-contained media round-trip, and that it
//! runs real FFmpeg filter graphs (not just a passthrough `null`).

mod common;

use anyhow::Result;
use ffmpeg_third_raw::ffmpeg_sys_the_third::{AVCodecID, AVPixelFormat};
use ffmpeg_third_raw::{
    AvFrameRef, Decoder, Demuxer, Encoder, Filter, Scaler, generate_test_frame,
};
use std::mem::transmute;

/// Drain every decoded frame out of a PNG file.
fn decode_all_png(path: &std::path::Path) -> Result<Vec<AvFrameRef>> {
    let mut demuxer = Demuxer::new(path.to_str().unwrap())?;
    let info = unsafe { demuxer.probe_input()? };
    let vstream = info
        .best_video()
        .ok_or_else(|| anyhow::anyhow!("no video stream"))?;

    let mut decoder = Decoder::new();
    decoder.setup_decoder(vstream, None)?;

    let mut frames = Vec::new();
    let feed = |demuxer: &mut Demuxer,
                decoder: &mut Decoder,
                frames: &mut Vec<AvFrameRef>|
     -> Result<()> {
        unsafe {
            loop {
                let (pkt, _) = demuxer.get_packet()?;
                let pkt = match pkt {
                    Some(p) => p,
                    None => {
                        frames.extend(decoder.decode_pkt(None)?.into_iter().map(|(f, _)| f));
                        return Ok(());
                    }
                };
                frames.extend(decoder.decode_pkt(Some(&pkt))?.into_iter().map(|(f, _)| f));
            }
        }
    };
    feed(&mut demuxer, &mut decoder, &mut frames)?;
    Ok(frames)
}

/// Build a filter graph whose endpoint matches `frame`'s format and actually
/// run it: `process_frame` both pushes `frame` in and pulls an output frame out.
fn run_filter(frame: &AvFrameRef, graph: &str) -> Result<AvFrameRef> {
    let width = frame.width as u32;
    let height = frame.height as u32;
    let pix_fmt: AVPixelFormat = unsafe { transmute(frame.format) };
    let mut filter = Filter::new();
    unsafe {
        filter.set_video_format(width, height, pix_fmt, 1)?;
        filter.parse(graph)?;
        filter.build()?;
        filter.process_frame(frame)
    }
}

#[test]
fn decode_filter_encode_roundtrip() -> Result<()> {
    // 1) Encode a synthetic RGB24 frame to a self-contained PNG.
    let src = common::path("test_filter_src.png");
    common::write_atomically(&src, |tmp| {
        let frame = unsafe { generate_test_frame() };
        let mut encoder = Encoder::new(AVCodecID::PNG)?;
        unsafe {
            encoder = encoder
                .with_width(frame.width)
                .with_height(frame.height)
                .with_pix_fmt(AVPixelFormat::RGB24)
                .open(None)?;
        }
        encoder.save_picture(&frame, tmp)
    })?;

    // 2) Demux + decode the PNG back into raw frames.
    let decoded = decode_all_png(&src)?;
    assert!(!decoded.is_empty(), "decoded no frames from source PNG");
    let width = decoded[0].width as u32;
    let height = decoded[0].height as u32;

    // 3) Run a real filter (halve the resolution) over every decoded frame.
    //    We filter in YUV420P, not RGB24: FFmpeg tags RGB24 frames as
    //    `csp:gbr range:pc`, which mismatches the graph's default `unknown`
    //    color props and spams a `[in] ... incoming frame ...` negotiation
    //    log. Convert back to RGB24 afterwards so the PNG encoder is happy.
    let mut filter = Filter::new();
    unsafe {
        filter.set_video_format(width, height, AVPixelFormat::YUV420P, 1)?;
        filter.parse("scale=iw/2:ih/2")?;
        filter.build()?;
    }
    let half_w = (width / 2) as u16;
    let half_h = (height / 2) as u16;
    let mut filtered = Vec::with_capacity(decoded.len());
    for frame in &decoded {
        let mut to_yuv = Scaler::new();
        let yuv =
            to_yuv.process_frame(frame, width as u16, height as u16, AVPixelFormat::YUV420P)?;
        clear_color_props(&yuv);
        let out = unsafe { filter.process_frame(&yuv)? };
        assert_eq!(out.width as u32, half_w as u32);
        assert_eq!(out.height as u32, half_h as u32);
        let mut to_rgb = Scaler::new();
        let rgb = to_rgb.process_frame(
            &out,
            out.width as u16,
            out.height as u16,
            AVPixelFormat::RGB24,
        )?;
        filtered.push(rgb);
    }
    assert_eq!(filtered.len(), decoded.len(), "filter lost frames");

    // 4) Re-encode the resized frame and verify the file still round-trips
    //    through Demuxer + Decoder (closes the decode->filter->encode loop).
    let dst = common::path("test_filter_dst.png");
    let (fw, fh) = (filtered[0].width as i32, filtered[0].height as i32);
    common::write_atomically(&dst, |tmp| {
        let mut encoder = Encoder::new(AVCodecID::PNG)?;
        unsafe {
            encoder = encoder
                .with_width(fw)
                .with_height(fh)
                .with_pix_fmt(AVPixelFormat::RGB24)
                .open(None)?;
        }
        encoder.save_picture(&filtered[0], tmp)
    })?;
    let redecoded = decode_all_png(&dst)?;
    assert!(!redecoded.is_empty(), "filtered output did not decode");
    assert_eq!(redecoded[0].width as i32, fw);
    assert_eq!(redecoded[0].height as i32, fh);

    Ok(())
}

/// The filtered output must actually carry pixel data (not an empty shell),
/// proving the graph really processed the input frame.
fn assert_has_pixels(out: &AvFrameRef) {
    assert!(!out.data[0].is_null(), "filtered frame has no pixel data");
    assert!(out.linesize[0] > 0, "filtered frame has no data linesize");
}

/// Force the frame's color properties to "unspecified". The buffer/filters
/// source link defaults to unknown color props; a frame tagged with explicit
/// ones (e.g. `gbr`/`pc`) therefore makes FFmpeg emit a benign but noisy
/// `filter context - ... incoming frame -` renegotiation log.
fn clear_color_props(frame: &AvFrameRef) {
    unsafe {
        // AVCOL_SPC_UNSPECIFIED == 2, AVCOL_RANGE_UNSPECIFIED == 0.
        // `colorspace` (no underscore) and `color_range` are bindgen newtype
        // enums, so their raw discriminant lives in `.0`.
        (*frame.ptr()).colorspace.0 = 2;
        (*frame.ptr()).color_range.0 = 0;
    }
}

/// Exercise the `Filter` graph parser with a variety of real filters and
/// assert the geometry / format actually changed as each filter dictates.
///
/// NOTE: `av_buffersrc_add_frame` unrefs the frame it is given, so every run
/// feeds a *clone* to keep assertions independent.
#[test]
fn filter_real_graph_matrix() -> Result<()> {
    const W: u16 = 1024;
    const H: u16 = 1024;

    // NOTE: the graphs are fed a YUV420P frame rather than raw RGB24 from
    // `generate_test_frame`. Feeding RGB24 makes FFmpeg tag the frame as
    // `csp:gbr range:pc`, which mismatches the graph's default `unknown`
    // color props and spams a `[in] ... incoming frame ...` negotiation log
    // for every graph.
    let mut scaler = Scaler::new();
    let frame = unsafe {
        let rgb = generate_test_frame();
        scaler.process_frame(&rgb, W, H, AVPixelFormat::YUV420P)?
    };
    clear_color_props(&frame);

    // hflip mirrors horizontally, keeping geometry intact but producing data.
    let flipped = run_filter(&frame.clone(), "hflip")?;
    assert_eq!((flipped.width, flipped.height), (W as i32, H as i32));
    assert_has_pixels(&flipped);

    // scale resizes to an exact target.
    let scaled = run_filter(&frame.clone(), "scale=320:640")?;
    assert_eq!((scaled.width, scaled.height), (320, 640));
    assert_has_pixels(&scaled);

    // transpose rotates, swapping width/height (non-square input proves it).
    let rotated = run_filter(&scaled.clone(), "transpose=1")?;
    assert_eq!((rotated.width, rotated.height), (640, 320));
    assert_has_pixels(&rotated);

    // format converts the pixel format (YUV input -> RGB output).
    let rgb = run_filter(&frame.clone(), "format=rgb24")?;
    let rgb_fmt: AVPixelFormat = unsafe { transmute(rgb.format) };
    assert_eq!(rgb_fmt, AVPixelFormat::RGB24);
    assert_has_pixels(&rgb);

    // A composite chain mixes multiple real filters in one graph.
    let chained = run_filter(&frame.clone(), "hflip,negate,scale=iw/2:ih/2")?;
    assert_eq!(
        (chained.width, chained.height),
        (W as i32 / 2, H as i32 / 2)
    );
    assert_has_pixels(&chained);

    Ok(())
}
