use crate::{AvFrameRef, bail_ffmpeg};
use anyhow::Error;
use ffmpeg_sys_the_third::{
    AVChannelLayout, AVFrame, AVSampleFormat, SwrContext, av_channel_layout_default,
    av_frame_alloc, av_frame_copy_props, av_frame_free, swr_alloc_set_opts2, swr_convert_frame,
    swr_free, swr_init,
};
use std::mem::transmute;
use std::ptr;

pub struct Resample {
    format: AVSampleFormat,
    sample_rate: u32,
    channels: usize,
    ctx: *mut SwrContext,
}

unsafe impl Send for Resample {}

impl Drop for Resample {
    fn drop(&mut self) {
        self.reset();
    }
}

impl Resample {
    pub fn new(format: AVSampleFormat, rate: u32, channels: usize) -> Self {
        Self {
            format,
            channels,
            sample_rate: rate,
            ctx: ptr::null_mut(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
        self.reset();
    }

    pub fn set_channels(&mut self, channels: usize) {
        self.channels = channels;
        self.reset();
    }

    fn reset(&mut self) {
        if !self.ctx.is_null() {
            unsafe {
                swr_free(&mut self.ctx);
                self.ctx = ptr::null_mut();
            }
        }
    }

    unsafe fn setup_swr(&mut self, frame_ptr: *mut AVFrame) -> Result<(), Error> {
        unsafe {
            if !self.ctx.is_null() {
                return Ok(());
            }
            let mut layout = AVChannelLayout::empty();
            av_channel_layout_default(&mut layout, self.channels as libc::c_int);

            let ret = swr_alloc_set_opts2(
                &mut self.ctx,
                ptr::addr_of_mut!(layout),
                self.format,
                self.sample_rate as libc::c_int,
                ptr::addr_of_mut!((*frame_ptr).ch_layout),
                transmute::<i32, AVSampleFormat>((*frame_ptr).format),
                (*frame_ptr).sample_rate,
                0,
                ptr::null_mut(),
            );
            bail_ffmpeg!(ret);

            let ret = swr_init(self.ctx);
            bail_ffmpeg!(ret);

            Ok(())
        }
    }

    /// Resample an audio frame
    pub fn process_frame(&mut self, frame: &AvFrameRef) -> Result<AvFrameRef, Error> {
        if !frame.hw_frames_ctx.is_null() {
            anyhow::bail!("Hardware frames are not supported in this software re-sampler");
        }

        unsafe {
            self.setup_swr(frame.ptr())?;

            let out_frame = av_frame_alloc();
            av_frame_copy_props(out_frame, frame.ptr());
            (*out_frame).sample_rate = self.sample_rate as libc::c_int;
            (*out_frame).format = transmute::<AVSampleFormat, i32>(self.format);
            av_channel_layout_default(&mut (*out_frame).ch_layout, self.channels as libc::c_int);

            let ret = swr_convert_frame(self.ctx, out_frame, frame.ptr());
            bail_ffmpeg!(ret, {
                av_frame_free(&mut (out_frame as *mut _));
            });

            Ok(AvFrameRef::new(out_frame))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use ffmpeg_sys_the_third::{AVChannelLayout, av_frame_get_buffer};

    /// Allocate a single-channel-agnostic audio frame with the given layout.
    unsafe fn audio_frame(format: AVSampleFormat, rate: u32, channels: usize) -> AvFrameRef {
        unsafe {
            let frame = av_frame_alloc();
            (*frame).format = format.0;
            (*frame).sample_rate = rate as libc::c_int;
            let mut layout = AVChannelLayout::empty();
            av_channel_layout_default(&mut layout, channels as libc::c_int);
            (*frame).ch_layout = layout;
            (*frame).nb_samples = 1024;
            av_frame_get_buffer(frame, 0);
            AvFrameRef::new(frame)
        }
    }

    unsafe fn channels_of(frame: &AvFrameRef) -> usize {
        unsafe { (*frame.ptr()).ch_layout.nb_channels as usize }
    }

    #[test]
    fn resample_changes_rate_and_format() -> Result<()> {
        unsafe {
            let src = audio_frame(AVSampleFormat::S16P, 48_000, 2);
            let mut rs = Resample::new(AVSampleFormat::FLTP, 44_100, 2);
            assert_eq!(rs.sample_rate(), 44_100);
            assert_eq!(rs.channels(), 2);

            let out = rs.process_frame(&src)?;
            assert_eq!(out.sample_rate, 44_100);
            assert_eq!((*out.ptr()).format, AVSampleFormat::FLTP.0);
            assert_eq!(channels_of(&out), 2);
            assert!((*out.ptr()).nb_samples > 0);
            Ok(())
        }
    }

    #[test]
    fn resample_can_change_channel_count() -> Result<()> {
        unsafe {
            // Downmix stereo input to mono output.
            let src = audio_frame(AVSampleFormat::S16P, 48_000, 2);
            let mut rs = Resample::new(AVSampleFormat::S16P, 48_000, 1);
            assert_eq!(rs.channels(), 1);

            let out = rs.process_frame(&src)?;
            assert_eq!(channels_of(&out), 1);
            assert_eq!((*out.ptr()).sample_rate, 48_000);
            Ok(())
        }
    }

    #[test]
    fn resample_setter_resets_configuration() -> Result<()> {
        unsafe {
            let src = audio_frame(AVSampleFormat::FLTP, 44_100, 1);
            let mut rs = Resample::new(AVSampleFormat::FLTP, 44_100, 1);

            rs.set_sample_rate(22_050);
            assert_eq!(rs.sample_rate(), 22_050);
            let out = rs.process_frame(&src)?;
            assert_eq!((*out.ptr()).sample_rate, 22_050);

            rs.set_channels(2);
            assert_eq!(rs.channels(), 2);
            let out = rs.process_frame(&src)?;
            assert_eq!(channels_of(&out), 2);
            Ok(())
        }
    }

    #[test]
    fn resample_reuses_context() -> Result<()> {
        unsafe {
            let src = audio_frame(AVSampleFormat::S16P, 48_000, 2);
            let mut rs = Resample::new(AVSampleFormat::FLTP, 48_000, 2);
            let first = rs.process_frame(&src)?;
            let second = rs.process_frame(&src)?;
            // Both succeed; context is not rebuilt incorrectly across calls.
            assert_eq!((*first.ptr()).nb_samples, (*second.ptr()).nb_samples);
            Ok(())
        }
    }
}
