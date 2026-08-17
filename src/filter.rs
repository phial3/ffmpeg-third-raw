use crate::{AvFrameRef, bail_ffmpeg, cstr, rstr, set_opts};
use anyhow::Error;
use ffmpeg_sys_the_third::{
    AVChannelLayout, AVFilter, AVFilterContext, AVFilterGraph, AVPixelFormat, AVSampleFormat,
    av_buffersink_get_frame, av_buffersrc_add_frame, av_channel_layout_default, av_frame_alloc,
    av_frame_free, av_get_pix_fmt_name, av_get_sample_fmt_name, av_strdup, avfilter_get_by_name,
    avfilter_graph_alloc, avfilter_graph_alloc_filter, avfilter_graph_config,
    avfilter_graph_create_filter, avfilter_graph_free, avfilter_graph_parse_ptr,
    avfilter_inout_alloc, avfilter_inout_free,
};
use std::collections::HashMap;
use std::ptr;

pub struct Filter {
    graph: *mut AVFilterGraph,
    src_ctx: *mut AVFilterContext,
    dst_ctx: *mut AVFilterContext,
}

unsafe impl Send for Filter {}

impl Default for Filter {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        if !self.graph.is_null() {
            unsafe { avfilter_graph_free(&mut self.graph) };
            self.graph = ptr::null_mut();
        }
    }
}

impl Filter {
    pub fn new() -> Self {
        Self {
            graph: unsafe { avfilter_graph_alloc() },
            src_ctx: ptr::null_mut(),
            dst_ctx: ptr::null_mut(),
        }
    }

    /// Create a source/sink pair for a raw frame endpoint. The source must be
    /// configured with the format *at creation time* (the `buffer`/`abuffer`
    /// filters reject an un-configured sink), so this is the phase where the
    /// media format is declared. Must run before [parse].
    ///
    /// # Safety
    ///
    /// The internal filter graph must be valid and not yet configured.
    unsafe fn create_src_dst(
        &mut self,
        src_int: *const AVFilter,
        args: &str,
        src_label: &str,
        dst_name: &str,
        dst_label: &str,
    ) -> Result<(), Error> {
        unsafe {
            let dst = avfilter_get_by_name(cstr!(dst_name));
            let mut src_ctx = ptr::null_mut();
            let mut dst_ctx = ptr::null_mut();
            let ret = avfilter_graph_create_filter(
                &mut src_ctx,
                src_int,
                cstr!(src_label),
                cstr!(args),
                ptr::null_mut(),
                self.graph,
            );
            bail_ffmpeg!(ret, "Failed to create filter source");
            let ret = avfilter_graph_create_filter(
                &mut dst_ctx,
                dst,
                cstr!(dst_label),
                ptr::null_mut(),
                ptr::null_mut(),
                self.graph,
            );
            bail_ffmpeg!(ret, "Failed to create filter sink");

            self.src_ctx = src_ctx;
            self.dst_ctx = dst_ctx;
            Ok(())
        }
    }

    /// # Safety
    /// Declare a **video** input. Creates the `buffer`/`buffersink` endpoint
    /// with the given geometry. Must be called before [parse].
    pub unsafe fn set_video_format(
        &mut self,
        width: u32,
        height: u32,
        pix_fmt: AVPixelFormat,
        framerate: u32,
    ) -> Result<(), Error> {
        unsafe {
            if self.graph.is_null() {
                anyhow::bail!("Filter graph is null.");
            }
            let pix_name = rstr!(av_get_pix_fmt_name(pix_fmt)).to_string();
            let args = format!(
                "video_size={}x{}:pix_fmt={}:time_base=1/{}",
                width, height, pix_name, framerate
            );
            let src = avfilter_get_by_name(cstr!("buffer"));
            self.create_src_dst(src, &args, "in", "buffersink", "out")
        }
    }

    /// # Safety
    /// Declare an **audio** input. Creates the `abuffer`/`abuffersink` endpoint
    /// with the given rate, format and channel count. Must be called before
    /// [parse].
    pub unsafe fn set_audio_format(
        &mut self,
        sample_rate: u32,
        sample_fmt: AVSampleFormat,
        channels: u32,
    ) -> Result<(), Error> {
        unsafe {
            if self.graph.is_null() {
                anyhow::bail!("Filter graph is null.");
            }
            let fmt_name = rstr!(av_get_sample_fmt_name(sample_fmt)).to_string();
            let mut layout = AVChannelLayout::empty();
            av_channel_layout_default(&mut layout, channels as libc::c_int);
            let args = format!(
                "sample_rate={}:sample_fmt={}:channel_layout={}",
                sample_rate, fmt_name, layout.u.mask
            );
            let src = avfilter_get_by_name(cstr!("abuffer"));
            self.create_src_dst(src, &args, "in", "abuffersink", "out")
        }
    }

    /// Parse filter from string using [avfilter_graph_parse2].
    ///
    /// One of [set_video_format] or [set_audio_format] must have been run
    /// first to declare the endpoint. Call [build] afterwards.
    ///
    /// https://ffmpeg.org/ffmpeg-filters.html
    ///
    /// # Safety
    ///
    /// All internal FFmpeg filter graph pointers must be valid and freed
    /// through this struct's `Drop`. `graph` must be a well-formed filter
    /// description.
    pub unsafe fn parse(&mut self, graph_descr: &str) -> Result<(), Error> {
        unsafe {
            if self.graph.is_null() {
                anyhow::bail!("Filter graph is null.");
            }
            // Mirror ffmpeg's filter_video.c: the graph's OUTPUT terminal is
            // the source, the graph's INPUT terminal is the sink, and the
            // terminal labels are what the filter description may reference.
            let mut inputs = avfilter_inout_alloc();
            let mut outputs = avfilter_inout_alloc();

            (*outputs).name = av_strdup(cstr!("in"));
            (*outputs).filter_ctx = self.src_ctx;
            (*outputs).pad_idx = 0;
            (*outputs).next = ptr::null_mut();

            (*inputs).name = av_strdup(cstr!("out"));
            (*inputs).filter_ctx = self.dst_ctx;
            (*inputs).pad_idx = 0;
            (*inputs).next = ptr::null_mut();

            let ret = avfilter_graph_parse_ptr(
                self.graph,
                cstr!(graph_descr),
                &mut inputs,
                &mut outputs,
                ptr::null_mut(),
            );
            if !inputs.is_null() {
                avfilter_inout_free(&mut inputs);
            }
            if !outputs.is_null() {
                avfilter_inout_free(&mut outputs);
            }
            bail_ffmpeg!(ret, "Failed to parse graph");
            Ok(())
        }
    }

    pub fn add_filter(
        &mut self,
        name: &str,
        options: Option<HashMap<String, String>>,
    ) -> Result<*mut AVFilterContext, Error> {
        if self.graph.is_null() {
            anyhow::bail!("Filter graph is null.");
        }
        unsafe {
            let filter = avfilter_get_by_name(cstr!(name));
            if filter.is_null() {
                anyhow::bail!("Filter {} not found", name);
            }
            let flt = avfilter_graph_alloc_filter(self.graph, filter, ptr::null_mut());
            if flt.is_null() {
                anyhow::bail!("Filter {} not found", name);
            }
            if let Some(opt) = options {
                set_opts(flt as *mut libc::c_void, opt)?;
            }
            Ok(flt)
        }
    }

    /// Build (finalize/configure) the parsed filter graph.
    ///
    /// # Safety
    ///
    /// The internal filter graph must be valid, fully parsed, and not yet
    /// freed.
    pub unsafe fn build(&mut self) -> Result<(), Error> {
        unsafe {
            let ret = avfilter_graph_config(self.graph, ptr::null_mut());
            bail_ffmpeg!(ret, "Failed to build filter");
            Ok(())
        }
    }

    /// Push a frame through the filter graph and return the filtered frame.
    ///
    /// # Safety
    ///
    /// The internal filter graph must be valid and built. The returned frame
    /// owns FFmpeg buffers that must not be freed manually.
    pub unsafe fn process_frame(&mut self, frame: &AvFrameRef) -> Result<AvFrameRef, Error> {
        if self.graph.is_null() {
            anyhow::bail!("Filter graph is null.");
        }
        unsafe {
            let ret = av_buffersrc_add_frame(self.src_ctx, frame.ptr());
            bail_ffmpeg!(ret, "Failed to add frame to filter source");

            let out_frame = av_frame_alloc();
            let ret = av_buffersink_get_frame(self.dst_ctx, out_frame);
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
    use crate::AvFrameRef;
    use anyhow::Result;
    use ffmpeg_sys_the_third::{AVPixelFormat, av_frame_get_buffer};

    unsafe fn make_video_frame(width: u32, height: u32) -> AvFrameRef {
        unsafe {
            let frame = av_frame_alloc();
            (*frame).width = width as libc::c_int;
            (*frame).height = height as libc::c_int;
            (*frame).format = AVPixelFormat::YUV420P.0 as libc::c_int;
            av_frame_get_buffer(frame, 0);
            AvFrameRef::new(frame)
        }
    }

    /// `null` describes a straight pass-through of a single-frame buffer.
    #[test]
    fn filter_parse_build_and_null_graph() -> Result<()> {
        unsafe {
            let flt = Filter::new();
            // Source/sink contexts are created lazily by set_video_format.
            assert!(flt.src_ctx.is_null() && flt.dst_ctx.is_null());
            assert!(!flt.graph.is_null());

            let mut flt = Filter::new();
            flt.set_video_format(64, 64, AVPixelFormat::YUV420P, 25)?;
            assert!(!flt.src_ctx.is_null() && !flt.dst_ctx.is_null());
            flt.parse("null")?;
            flt.build()?;
            Ok(())
        }
    }

    #[test]
    fn filter_audio_format_creates_abuffer_endpoint() -> Result<()> {
        unsafe {
            let mut flt = Filter::new();
            flt.set_audio_format(48_000, AVSampleFormat::S16P, 2)?;
            assert!(!flt.src_ctx.is_null() && !flt.dst_ctx.is_null());
            flt.parse("anull")?;
            flt.build()?;
            Ok(())
        }
    }

    #[test]
    fn filter_add_filter_unknown_name_errors() -> Result<()> {
        let mut flt = Filter::new();
        let r = flt.add_filter("filter_does_not_exist_xyz", None);
        assert!(r.is_err());
        Ok(())
    }

    #[test]
    fn filter_add_filter_requires_non_null_graph() -> Result<()> {
        let mut flt = Filter {
            graph: ptr::null_mut(),
            src_ctx: ptr::null_mut(),
            dst_ctx: ptr::null_mut(),
        };
        let r = flt.add_filter("null", None);
        assert!(r.is_err());
        Ok(())
    }

    #[test]
    fn filter_process_frame_hflip() -> Result<()> {
        unsafe {
            let mut flt = Filter::new();
            flt.set_video_format(64, 64, AVPixelFormat::YUV420P, 25)?;
            flt.parse("hflip")?;
            flt.build()?;
            let src = make_video_frame(64, 64);
            let out = flt.process_frame(&src)?;
            // hflip preserves geometry.
            assert_eq!((*out.ptr()).width, 64);
            assert_eq!((*out.ptr()).height, 64);
            Ok(())
        }
    }

    #[test]
    fn filter_process_frame_changes_size() -> Result<()> {
        unsafe {
            let mut flt = Filter::new();
            flt.set_video_format(64, 64, AVPixelFormat::YUV420P, 25)?;
            flt.parse("scale=128:96")?;
            flt.build()?;
            let src = make_video_frame(64, 64);
            let out = flt.process_frame(&src)?;
            assert_eq!((*out.ptr()).width, 128);
            assert_eq!((*out.ptr()).height, 96);
            Ok(())
        }
    }

    #[test]
    fn filter_default_reuses_builtin() {
        // Default-derived instance holds a freshly allocated graph.
        let flt: Filter = Default::default();
        assert!(!flt.graph.is_null());
    }
}
