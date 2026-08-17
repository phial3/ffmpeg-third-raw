use crate::{
    AvFrameRef, AvPacketRef, bail_ffmpeg, cstr, free_cstr, get_ffmpeg_error_msg, options_to_dict,
};
use anyhow::{Error, Result, bail};
use ffmpeg_sys_the_third::AVPictureType;
use ffmpeg_sys_the_third::{
    AVChannelLayout, AVCodec, AVCodecContext, AVCodecID, AVERROR, AVERROR_EOF, AVFrame,
    AVPixelFormat, AVRational, AVSampleFormat, av_channel_layout_default, av_d2q, av_inv_q,
    av_packet_alloc, av_packet_free, avcodec_alloc_context3, avcodec_find_encoder,
    avcodec_find_encoder_by_name, avcodec_free_context, avcodec_open2, avcodec_receive_packet,
    avcodec_send_frame,
};
#[cfg(feature = "avcodec_version_greater_than_61_13")]
use ffmpeg_sys_the_third::{AVCodecConfig, avcodec_get_supported_config};

use libc::EAGAIN;
use std::collections::HashMap;
use std::io::Write;
use std::{ptr, slice};

pub struct Encoder {
    ctx: *mut AVCodecContext,
    codec: *const AVCodec,
    dst_stream_index: Option<i32>,
}

unsafe impl Send for Encoder {}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            if !self.ctx.is_null() {
                avcodec_free_context(&mut self.ctx);
            }
        }
    }
}

impl Encoder {
    /// Create a new encoder by codec id
    pub fn new(codec: AVCodecID) -> Result<Self> {
        unsafe {
            let codec = avcodec_find_encoder(codec);
            if codec.is_null() {
                bail!("codec not found");
            }
            Self::new_with_codec(codec)
        }
    }

    /// Create a new encoder by name
    pub fn new_with_name(name: &str) -> Result<Self> {
        let c_name = cstr!(name);
        let codec = unsafe { avcodec_find_encoder_by_name(c_name) };
        free_cstr!(c_name);
        if codec.is_null() {
            bail!("codec not found");
        }
        unsafe { Self::new_with_codec(codec) }
    }

    /// Create a new encoder with a specific codec instance
    ///
    /// # Safety
    ///
    /// `codec` must point to a valid, initialized `AVCodec`, or be a null
    /// pointer, for the whole call.
    pub unsafe fn new_with_codec(codec: *const AVCodec) -> Result<Self> {
        unsafe {
            let ctx = avcodec_alloc_context3(codec);
            if ctx.is_null() {
                bail!("context allocation failed");
            }
            // set some defaults
            (*ctx).time_base = AVRational { num: 1, den: 1 };
            Ok(Self {
                ctx,
                codec,
                dst_stream_index: None,
            })
        }
    }

    /// Get the codec
    pub fn codec(&self) -> *const AVCodec {
        self.codec
    }

    /// Get the codec context
    pub fn codec_context(&self) -> *const AVCodecContext {
        self.ctx
    }

    #[cfg(feature = "avcodec_version_greater_than_61_13")]
    /// List supported configs (see [avcodec_get_supported_config])
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` and `AVCodec` must be valid and
    /// non-null for the duration of the call. `T` must be the correct C type
    /// for `cfg`.
    pub unsafe fn list_configs<'a, T>(&mut self, cfg: AVCodecConfig) -> Result<&'a [T], Error> {
        unsafe {
            let mut dst = ptr::null_mut();
            let mut num_dst = 0;
            let ret = avcodec_get_supported_config(
                self.ctx,
                self.codec,
                cfg,
                0,
                ptr::addr_of_mut!(dst) as _,
                &mut num_dst,
            );
            bail_ffmpeg!(ret);
            Ok(slice::from_raw_parts(dst, num_dst as usize))
        }
    }

    /// Store the destination stream index along with the encoder
    /// AVPacket's created by this encoder will have stream_index assigned to this value
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_stream_index(mut self, index: i32) -> Self {
        self.dst_stream_index = Some(index);
        self
    }

    /// Set the encoder bitrate
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_bitrate(self, bitrate: i64) -> Self {
        unsafe {
            (*self.ctx).bit_rate = bitrate;
            self
        }
    }

    /// Set the encoder sample rate (audio)
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_sample_rate(self, rate: i32) -> Result<Self> {
        unsafe {
            if (*self.ctx).time_base.num != 1 || (*self.ctx).time_base.den != 1 {
                bail!("Cannot assign sample_rate for a video encoder")
            }
            (*self.ctx).sample_rate = rate;
            (*self.ctx).time_base = AVRational { num: 1, den: rate };
            Ok(self)
        }
    }

    /// Set the encoder width in pixels
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_width(self, width: i32) -> Self {
        unsafe {
            (*self.ctx).width = width;
            self
        }
    }

    /// Set the encoder height in pixels
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_height(self, height: i32) -> Self {
        unsafe {
            (*self.ctx).height = height;
            self
        }
    }

    /// Set the encoder level (see AV_LEVEL_*)
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_level(self, level: i32) -> Self {
        unsafe {
            (*self.ctx).level = level;
            self
        }
    }

    /// Set the encoder profile (see AV_PROFILE_*)
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_profile(self, profile: i32) -> Self {
        unsafe {
            (*self.ctx).profile = profile;
            self
        }
    }

    /// Set the encoder framerate
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_framerate(self, fps: f32) -> Result<Self> {
        unsafe {
            if (*self.ctx).time_base.num != 1 || (*self.ctx).time_base.den != 1 {
                bail!("Cannot assign framerate for an audio encoder")
            }
            let q = av_d2q(fps as f64, 90_000);
            (*self.ctx).framerate = q;
            (*self.ctx).time_base = av_inv_q(q);
            Ok(self)
        }
    }

    /// Set the encoder pixel format
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_pix_fmt(self, fmt: AVPixelFormat) -> Self {
        unsafe {
            (*self.ctx).pix_fmt = fmt;
            self
        }
    }

    /// Set the encoder sample format (audio)
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_sample_format(self, fmt: AVSampleFormat) -> Self {
        unsafe {
            (*self.ctx).sample_fmt = fmt;
            self
        }
    }

    /// Set the encoder channel layout (audio)
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_channel_layout(self, layout: AVChannelLayout) -> Self {
        unsafe {
            (*self.ctx).ch_layout = layout;
            self
        }
    }

    /// Set the encoder channel layout using number of channels (audio)
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null.
    pub unsafe fn with_default_channel_layout(self, channels: i32) -> Self {
        unsafe {
            let mut layout = AVChannelLayout::empty();
            av_channel_layout_default(&mut layout, channels);
            (*self.ctx).ch_layout = layout;
            self
        }
    }

    /// Apply options to context
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` must be valid and non-null. The
    /// returned pointer passed to `fx` must not be stored beyond the clean
    /// documentation of an `AVCodecContext` owned by this encoder.
    pub unsafe fn with_options<F>(self, fx: F) -> Self
    where
        F: FnOnce(*mut AVCodecContext),
    {
        fx(self.ctx);
        self
    }

    /// Open the encoder so that you can start encoding frames (see [avcodec_open2])
    ///
    /// # Safety
    ///
    /// The internal FFmpeg `AVCodecContext` and `AVCodec` must be valid and
    /// non-null for the duration of the call.
    pub unsafe fn open(self, options: Option<HashMap<String, String>>) -> Result<Self> {
        unsafe {
            assert!(!self.ctx.is_null());

            let mut options = if let Some(options) = options {
                options_to_dict(options)?
            } else {
                ptr::null_mut()
            };
            let ret = avcodec_open2(self.ctx, self.codec, &mut options);
            bail_ffmpeg!(ret);
            Ok(self)
        }
    }

    /// Encode a frame, returning a number of [AvPacketRef]
    /// MAKE SURE TIMESTAMP ARE SET CORRECTLY
    pub fn encode_frame(&mut self, frame: Option<&AvFrameRef>) -> Result<Vec<AvPacketRef>> {
        match frame {
            Some(f) => {
                // always reset pict_type, this can be set by the decoder,
                // but it confuses the encoder
                let mut f_clone = f.clone();
                f_clone.pict_type = AVPictureType::NONE;
                unsafe { self.encode_frame_internal(f_clone.ptr()) }
            }
            None => unsafe { self.encode_frame_internal(ptr::null_mut()) },
        }
    }

    unsafe fn encode_frame_internal(&mut self, frame: *mut AVFrame) -> Result<Vec<AvPacketRef>> {
        unsafe {
            let mut packets = Vec::new();
            let mut ret = avcodec_send_frame(self.ctx, frame);
            if ret < 0 && ret != AVERROR(EAGAIN) {
                bail!(get_ffmpeg_error_msg(ret));
            }

            while ret >= 0 || ret == AVERROR(EAGAIN) {
                let pkt = av_packet_alloc();
                ret = avcodec_receive_packet(self.ctx, pkt);
                if ret != 0 {
                    av_packet_free(&mut (pkt as *mut _));
                    if ret == AVERROR(EAGAIN) || ret == AVERROR_EOF {
                        break;
                    }
                    bail!(get_ffmpeg_error_msg(ret));
                }
                (*pkt).time_base = (*self.ctx).time_base;
                if (*pkt).duration == 0 {
                    (*pkt).duration = 1; // Set duration to 1 for video packets (CFR) if not already set
                }
                if let Some(idx) = self.dst_stream_index {
                    (*pkt).stream_index = idx;
                }
                packets.push(AvPacketRef::new(pkt));
            }
            Ok(packets)
        }
    }

    /// Encode a single frame and write it to disk
    pub fn save_picture(mut self, frame: &AvFrameRef, dst: &str) -> Result<()> {
        let mut fout = std::fs::File::create(dst)?;

        for pkt in self.encode_frame(Some(frame))? {
            let pkt_slice = unsafe { slice::from_raw_parts(pkt.data, pkt.size as usize) };
            fout.write_all(pkt_slice)?;
        }
        for pkt in self.encode_frame(None)? {
            let pkt_slice = unsafe { slice::from_raw_parts(pkt.data, pkt.size as usize) };
            fout.write_all(pkt_slice)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate_test_frame;

    /// Directory that holds test media generated by the unit tests.
    const OUT: &str = "output";

    #[test]
    fn test_encode_png() -> Result<(), Error> {
        let frame = unsafe { generate_test_frame() };
        let mut encoder = Encoder::new(AVCodecID::PNG)?;
        encoder = unsafe { encoder.with_width(frame.width).with_height(frame.height) };

        #[cfg(feature = "avcodec_version_greater_than_61_13")]
        let pix_fmts: &[AVPixelFormat] =
            unsafe { encoder.list_configs(AVCodecConfig::PIX_FORMAT)? };
        #[cfg(not(feature = "avcodec_version_greater_than_61_13"))]
        let pix_fmts = [AVPixelFormat::YUV420P];

        encoder = unsafe { encoder.with_pix_fmt(pix_fmts[0]).open(None)? };

        std::fs::create_dir_all(format!("{OUT}/.tmp_png"))?;
        encoder.save_picture(&frame, &format!("{OUT}/.tmp_png/test.png"))?;
        std::fs::rename(
            format!("{OUT}/.tmp_png/test.png"),
            format!("{OUT}/test.png"),
        )?;
        let _ = std::fs::remove_dir_all(format!("{OUT}/.tmp_png"));
        Ok(())
    }
}
