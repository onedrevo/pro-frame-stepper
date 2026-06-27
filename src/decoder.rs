//! Frame-accurate video decoder using FFmpeg.

use ffmpeg_next::{
    codec,
    format,
    media::Type,
    rescale,
    software::scaling::{context::Context as SwsContext, flag::Flags as SwsFlags},
    threading::Config,
    util::frame::video::Video,
};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub total_frames: i64,
    pub fps_num: i32,
    pub fps_den: i32,
    pub codec_name: String,
}

impl VideoInfo {
    pub fn fps(&self) -> f64 {
        if self.fps_den == 0 {
            0.0
        } else {
            self.fps_num as f64 / self.fps_den as f64
        }
    }

    pub fn frame_to_ts(&self, frame_index: i64) -> i64 {
        if self.fps_num == 0 {
            return 0;
        }
        frame_index * self.fps_den as i64 / self.fps_num as i64
    }
}

#[derive(Debug)]
pub struct DecodedFrame {
    pub index: i64,
    pub timestamp: i64,
    pub rgba: Vec<u8>,
}

#[derive(Debug)]
pub enum DecoderError {
    Io(std::io::Error),
    Ffmpeg(ffmpeg_next::Error),
    NoVideoStream,
    SeekFailed(String),
    DecodeFailed(String),
    ScaleFailed(String),
}

impl std::fmt::Display for DecoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecoderError::Io(e) => write!(f, "IO error: {}", e),
            DecoderError::Ffmpeg(e) => write!(f, "FFmpeg error: {}", e),
            DecoderError::NoVideoStream => write!(f, "No video stream found in file"),
            DecoderError::SeekFailed(msg) => write!(f, "Seek failed: {}", msg),
            DecoderError::DecodeFailed(msg) => write!(f, "Decode failed: {}", msg),
            DecoderError::ScaleFailed(msg) => write!(f, "Scale failed: {}", msg),
        }
    }
}

impl From<std::io::Error> for DecoderError {
    fn from(e: std::io::Error) -> Self {
        DecoderError::Io(e)
    }
}

impl From<ffmpeg_next::Error> for DecoderError {
    fn from(e: ffmpeg_next::Error) -> Self {
        DecoderError::Ffmpeg(e)
    }
}

pub struct VideoDecoder {
    input_ctx: format::context::Input,
    video_stream_index: usize,
    decoder: codec::decoder::video::Video,
    scaler: SwsContext,
    info: VideoInfo,
}

impl VideoDecoder {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, DecoderError> {
        let path = path.as_ref();

        let input_ctx = format::input(path).map_err(|e| {
            DecoderError::Io(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("Failed to open '{}': {}", path.display(), e),
            ))
        })?;

        let video_stream = input_ctx
            .streams()
            .best(Type::Video)
            .ok_or(DecoderError::NoVideoStream)?;

        let video_stream_index = video_stream.index() as usize;

        // ffmpeg-next 8.1: .decoder().video() returns Video(Opened) directly,
        // no separate .open() call needed
        let mut decoder = codec::context::Context::from_parameters(video_stream.parameters())?
            .decoder()
            .video()
            .map_err(|e| DecoderError::Ffmpeg(e))?;

        // Set single-threaded for deterministic frame ordering
        decoder.set_threading(Config::count(1));

        let src_format = decoder.format();
        let dst_format = ffmpeg_next::format::Pixel::RGBA;
        let width = decoder.width();
        let height = decoder.height();

        let scaler = SwsContext::get(
            src_format,
            width,
            height,
            dst_format,
            width,
            height,
            SwsFlags::BICUBIC,
        )?;

        let fps_num = video_stream.avg_frame_rate().numerator();
        let fps_den = video_stream.avg_frame_rate().denominator();

        let total_frames = if input_ctx.duration() > 0 && fps_num > 0 {
            let duration_sec =
                input_ctx.duration() as f64 / rescale::TIME_BASE.denominator() as f64;
            let fps = fps_num as f64 / if fps_den != 0 { fps_den as f64 } else { 1.0 };
            (duration_sec * fps).ceil() as i64
        } else if video_stream.duration() > 0 && fps_num > 0 {
            let stream_tb = video_stream.time_base();
            let duration_sec = video_stream.duration() as f64
                * stream_tb.numerator() as f64
                / stream_tb.denominator() as f64;
            let fps = fps_num as f64 / if fps_den != 0 { fps_den as f64 } else { 1.0 };
            (duration_sec * fps).ceil() as i64
        } else {
            0
        };

        let codec_name = decoder.id().name().to_string();

        let info = VideoInfo {
            width,
            height,
            total_frames,
            fps_num,
            fps_den,
            codec_name: codec_name.clone(),
        };

        log::info!(
            "Opened '{}': {}x{} @ {:.2}fps ({}/{}), codec={}, est. frames={}",
            path.display(),
            width,
            height,
            info.fps(),
            fps_num,
            fps_den,
            codec_name,
            total_frames,
        );

        Ok(Self {
            input_ctx,
            video_stream_index,
            decoder,
            scaler,
            info,
        })
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    /// Seek to and decode exactly one frame at `target_frame_index`.
    pub fn step_to_frame(&mut self, target_frame_index: i64) -> Result<DecodedFrame, DecoderError> {
        let info = &self.info;

        if target_frame_index < 0 {
            return self.decode_first_frame();
        }
        if info.total_frames > 0 && target_frame_index >= info.total_frames {
            return Err(DecoderError::SeekFailed(format!(
                "Frame {} is beyond end of video ({} frames)",
                target_frame_index, info.total_frames
            )));
        }

        let target_ts = info.frame_to_ts(target_frame_index);

        // Seek backward to nearest keyframe before target_ts
        self.input_ctx.seek(-i64::MAX, ..target_ts).map_err(|e| {
            DecoderError::SeekFailed(format!(
                "Failed to seek to frame {} (ts={}) on stream {}: {}",
                target_frame_index, target_ts, self.video_stream_index, e
            ))
        })?;

        // FLUSH the decoder buffer — CRITICAL for frame accuracy
        // ffmpeg-next 8.1: flush() returns () not Result
        self.decoder.flush();

        log::debug!(
            "Sought to ts={} for frame {}, flushed decoder",
            target_ts,
            target_frame_index,
        );

        let mut decoded_count: i64 = 0;

        'packet_loop: for (stream, packet) in self.input_ctx.packets() {
            if stream.index() as usize != self.video_stream_index {
                continue;
            }

            let mut pkt = packet;
            pkt.rescale_ts(stream.time_base(), self.decoder.time_base());

            if let Err(e) = self.decoder.send_packet(&pkt) {
                log::warn!("Failed to send packet to decoder: {}", e);
                continue;
            }

            loop {
                let mut decoded_frame = Video::empty();

                match self.decoder.receive_frame(&mut decoded_frame) {
                    Ok(()) => {
                        let current_index = decoded_count;
                        decoded_count += 1;

                        if current_index == target_frame_index {
                            let rgba = self.scale_frame(&decoded_frame)?;
                            return Ok(DecodedFrame {
                                index: current_index,
                                timestamp: decoded_frame.pts().unwrap_or(0),
                                rgba,
                            });
                        }

                        if current_index > target_frame_index {
                            break 'packet_loop;
                        }
                    }
                    Err(ffmpeg_next::Error::Eof) => break,
                    Err(e) => {
                        log::warn!("Decode error: {}", e);
                        break;
                    }
                }
            }
        }

        // Drain the decoder for any remaining buffered frames
        self.decoder.send_eof().ok();
        loop {
            let mut decoded_frame = Video::empty();
            match self.decoder.receive_frame(&mut decoded_frame) {
                Ok(()) => {
                    let current_index = decoded_count;
                    decoded_count += 1;

                    if current_index == target_frame_index {
                        let rgba = self.scale_frame(&decoded_frame)?;
                        return Ok(DecodedFrame {
                            index: current_index,
                            timestamp: decoded_frame.pts().unwrap_or(0),
                            rgba,
                        });
                    }
                }
                Err(ffmpeg_next::Error::Eof) => break,
                Err(e) => {
                    log::warn!("Drain error: {}", e);
                    break;
                }
            }
        }

        Err(DecoderError::DecodeFailed(format!(
            "Could not decode frame {} after seeking and draining",
            target_frame_index
        )))
    }

    fn decode_first_frame(&mut self) -> Result<DecodedFrame, DecoderError> {
        self.decoder.flush();

        for (stream, packet) in self.input_ctx.packets() {
            if stream.index() as usize != self.video_stream_index {
                continue;
            }

            let mut pkt = packet;
            pkt.rescale_ts(stream.time_base(), self.decoder.time_base());

            if let Err(e) = self.decoder.send_packet(&pkt) {
                log::warn!("Failed to send first packet: {}", e);
                continue;
            }

            let mut decoded_frame = Video::empty();
            match self.decoder.receive_frame(&mut decoded_frame) {
                Ok(()) => {
                    let rgba = self.scale_frame(&decoded_frame)?;
                    return Ok(DecodedFrame {
                        index: 0,
                        timestamp: decoded_frame.pts().unwrap_or(0),
                        rgba,
                    });
                }
                Err(ffmpeg_next::Error::Eof) => continue,
                Err(e) => {
                    log::warn!("First frame decode error: {}", e);
                    continue;
                }
            }
        }

        Err(DecoderError::DecodeFailed("Could not decode first frame".into()))
    }

    fn scale_frame(&mut self, frame: &Video) -> Result<Vec<u8>, DecoderError> {
        let width = frame.width() as usize;
        let height = frame.height() as usize;

        let mut rgb_frame = Video::empty();

        self.scaler.run(frame, &mut rgb_frame).map_err(|e| {
            DecoderError::ScaleFailed(format!("sws_scale failed: {}", e))
        })?;

        let src_data = rgb_frame.data(0);
        let src_stride = rgb_frame.stride(0) as usize;

        if src_data.is_empty() || src_stride == 0 {
            return Err(DecoderError::ScaleFailed("Scaled frame has no data".into()));
        }

        let rgba_size = width * height * 4;
        let mut rgba_data = vec![0u8; rgba_size];
        let row_len = width * 4;

        for y in 0..height {
            let src_offset = y * src_stride;
            let dst_offset = y * row_len;

            if src_offset + row_len <= src_data.len() && dst_offset + row_len <= rgba_data.len() {
                rgba_data[dst_offset..dst_offset + row_len]
                    .copy_from_slice(&src_data[src_offset..src_offset + row_len]);
            }
        }

        Ok(rgba_data)
    }
}
