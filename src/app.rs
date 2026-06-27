//! egui application implementing the Pro Frame Stepper UI.
//! 
//! Note: FFmpeg contexts are not Send-safe, so decoding happens on the main thread.
//! To prevent freezing, we only decode when the user RELEASES the slider or presses a key.

use crate::decoder::{DecodedFrame, VideoDecoder};
use eframe::egui;
use std::path::PathBuf;

pub struct FrameStepperApp {
    /// The FFmpeg decoder (lives on main thread due to !Send constraint)
    decoder: Option<VideoDecoder>,
    
    current_frame: i64,
    current_rgba: Option<Vec<u8>>,
    frame_size: (usize, usize),
    texture_handle: Option<egui::TextureHandle>,
    status_message: String,
    current_file: Option<PathBuf>,
    
    /// The total number of frames for the slider.
    total_frames_slider_max: i64,
    
    /// Visual indicator for decoding state
    is_decoding: bool,
}

impl Default for FrameStepperApp {
    fn default() -> Self {
        Self {
            decoder: None,
            current_frame: 0,
            current_rgba: None,
            frame_size: (0, 0),
            texture_handle: None,
            status_message: String::from("Open a video file to begin."),
            current_file: None,
            total_frames_slider_max: 1,
            is_decoding: false,
        }
    }
}

impl eframe::App for FrameStepperApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // 1. Keyboard Input Handling
        let stepped = ctx.input(|i| {
            if i.key_pressed(egui::Key::Comma) || i.key_pressed(egui::Key::ArrowLeft) {
                Some(-1i64)
            } else if i.key_pressed(egui::Key::Period) || i.key_pressed(egui::Key::ArrowRight) {
                Some(1i64)
            } else {
                None
            }
        });

        if let Some(delta) = stepped {
            if self.decoder.is_some() {
                let new_frame = (self.current_frame + delta).max(0);
                if new_frame < self.total_frames_slider_max {
                    self.current_frame = new_frame;
                    self.decode_and_display(&ctx);
                } else if delta > 0 {
                     self.status_message = "At end of video.".into();
                }
            }
        }

        ctx.input(|i| {
            if i.key_pressed(egui::Key::Space) {
                self.capture_current_frame();
            }
        });

        // 2. UI Layout
        
        // Top panel: toolbar
        egui::Panel::top("menu").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.style_mut().spacing.item_spacing.x = 8.0;

                if ui.button("Open File").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Video Files", &["mp4", "mkv", "mov", "avi", "webm"])
                        .pick_file()
                    {
                        self.load_video(&path, &ctx);
                    }
                }

                if ui.button("Capture PNG").clicked() {
                    self.capture_current_frame();
                }

                ui.separator();
                ui.label("← `,` / `.` → | Capture: `Space`");
            });
        });

        // Central panel: frame display + Scrubber
        egui::CentralPanel::default().show(ui, |ui| {
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::Center), |ui| {
                
                // Video Frame Display
                if let Some(ref handle) = self.texture_handle {
                    let available = ui.available_size();

                    let (fw, fh) = self.frame_size;
                    if fw > 0 && fh > 0 {
                        let aspect = fw as f32 / fh as f32;
                        
                        // Reserve space for the slider
                        let slider_height = 40.0;
                        let display_area_height = available.y - slider_height;
                        
                        let mut display_w = available.x - 40.0;
                        let mut display_h = display_w / aspect;

                        if display_h > display_area_height {
                            display_h = display_area_height;
                            display_w = display_h * aspect;
                        }

                        display_w = display_w.max(100.0);
                        display_h = display_h.max(60.0);

                        let margin_x = (available.x - display_w) / 2.0;
                        ui.add_space(margin_x);
                        
                        ui.add(egui::Image::new(egui::load::SizedTexture::new(
                            handle.id(),
                            egui::vec2(display_w, display_h),
                        ))
                        .maintain_aspect_ratio(true)
                        .bg_fill(egui::Color32::BLACK));
                    }
                } else {
                    let text = egui::RichText::new("No video loaded\n\nClick 'Open File' to begin")
                        .size(20.0)
                        .weak();
                    ui.label(text);
                }

                // Scrubber (Slider)
                if self.decoder.is_some() && self.total_frames_slider_max > 1 {
                    ui.add_space(10.0);
                    
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label("🕒");
                            
                            let slider = egui::Slider::new(&mut self.current_frame, 0..=self.total_frames_slider_max)
                                .custom_formatter(|n, _| format!("{:.0}", n));
                            
                            let response = ui.add(slider);
                            
                            // CRITICAL: Only decode when the user RELEASES the slider.
                            // This prevents the UI from freezing during drag operations.
                            if response.lost_focus() && response.dragged() {
                                self.decode_and_display(&ctx);
                            }
                            
                            ui.label(format!("{:.0} / {}", self.current_frame, self.total_frames_slider_max));
                        });
                    });
                } else if self.decoder.is_some() {
                     ui.add_space(10.0);
                     ui.label("⚠️ Frame count unknown; slider disabled.");
                }
            });
        });

        // Bottom panel: info bar
        egui::Panel::bottom("info").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.style_mut().spacing.item_spacing.x = 16.0;

                if self.decoder.is_some() {
                    let info = self.decoder.as_ref().unwrap().info();
                    
                    ui.label(format!(
                        "Frame: {} / {}",
                        self.current_frame,
                        if info.total_frames > 0 {
                            info.total_frames.to_string()
                        } else {
                            "?".into()
                        }
                    ));

                    ui.label(format!("FPS: {:.2}", info.fps()));
                    ui.label(format!("{}x{}", info.width, info.height));
                    ui.label(format!("Codec: {}", info.codec_name));

                    // Show loading indicator if we are currently decoding
                    if self.is_decoding {
                         ui.spinner();
                         ui.label("Decoding...");
                    }
                } else {
                    ui.label("No video loaded");
                }

                ui.separator();

                if !self.status_message.is_empty() {
                    let color = if self.status_message.starts_with('✗') || self.status_message.starts_with('!') {
                        egui::Color32::LIGHT_RED
                    } else if self.status_message.starts_with('✓') {
                        egui::Color32::LIGHT_GREEN
                    } else {
                        egui::Color32::WHITE
                    };
                    ui.colored_label(color, &self.status_message);
                }
            });
        });
    }
}

impl FrameStepperApp {
    fn load_video(&mut self, path: &PathBuf, _ctx: &egui::Context) {
        self.status_message = format!("Loading {}...", path.file_name().map(|s| s.to_string_lossy()).unwrap_or_default());
        
        match VideoDecoder::open(path) {
            Ok(decoder) => {
                let info = decoder.info();
                
                // Store metadata in UI state
                self.frame_size = (info.width as usize, info.height as usize);
                let total = info.total_frames;
                if total > 0 {
                    self.total_frames_slider_max = total - 1; 
                } else {
                    self.total_frames_slider_max = 1; 
                }

                // Keep decoder on main thread
                self.decoder = Some(decoder);
                
                self.current_file = Some(path.clone());
                self.current_frame = 0;
                
                // Decode first frame immediately
                self.decode_and_display(_ctx);
                
                self.status_message = format!("✓ Loaded {}", path.display());
            }
            Err(e) => {
                self.status_message = format!("✗ Failed to load: {}", e);
                log::error!("Load error: {}", e);
            }
        }
    }

    fn decode_and_display(&mut self, ctx: &egui::Context) {
        if let Some(ref mut decoder) = self.decoder {
            self.is_decoding = true;
            
            // Request a repaint immediately so the "Decoding..." spinner shows up
            ctx.request_repaint();

            match decoder.step_to_frame(self.current_frame) {
                Ok(frame) => {
                    self.current_rgba = Some(frame.rgba);
                    self.is_decoding = false;
                    self.status_message = format!("Frame {}", self.current_frame);

                    // Update texture on GPU
                    if let Some(rgba) = &self.current_rgba {
                        let (w, h) = self.frame_size;
                        let color_image = egui::ColorImage::from_rgba_unmultiplied([w, h], rgba);
                        
                        match &mut self.texture_handle {
                            Some(handle) => {
                                handle.set(color_image, egui::TextureOptions::default());
                            }
                            None => {
                                let handle = ctx.load_texture(
                                    "video_frame",
                                    color_image,
                                    egui::TextureOptions::default(),
                                );
                                self.texture_handle = Some(handle);
                            }
                        }
                    }
                }
                Err(e) => {
                    self.is_decoding = false;
                    if e.to_string().contains("beyond end") {
                         self.current_frame = (self.total_frames_slider_max - 1).max(0);
                         // Try decoding the last valid frame silently
                         if let Ok(frame) = decoder.step_to_frame(self.current_frame) {
                             self.current_rgba = Some(frame.rgba);
                             if let Some(rgba) = &self.current_rgba {
                                 let (w, h) = self.frame_size;
                                 let color_image = egui::ColorImage::from_rgba_unmultiplied([w, h], rgba);
                                 if let Some(handle) = &mut self.texture_handle {
                                     handle.set(color_image, egui::TextureOptions::default());
                                 }
                             }
                         }
                    } else {
                        self.status_message = format!("Decode Error: {}", e);
                        log::error!("Decode error at frame {}: {}", self.current_frame, e);
                    }
                }
            }
        }
    }

    fn capture_current_frame(&mut self) {
        if let Some(rgba) = &self.current_rgba {
            let (w, h) = self.frame_size;

            match image::ImageBuffer::<image::Rgba<u8>, Vec<u8>>::from_raw(w as u32, h as u32, rgba.clone()) {
                Some(buffer) => {
                    let stem = self.current_file
                        .as_ref()
                        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
                        .unwrap_or_else(|| "capture".into());

                    let output_path = format!("{}_frame_{:06}.png", stem, self.current_frame);

                    match buffer.save(&output_path) {
                        Ok(()) => {
                            self.status_message = format!("✓ Saved to {}", output_path);
                            log::info!("Captured frame {} to {}", self.current_frame, output_path);
                        }
                        Err(e) => {
                            self.status_message = format!("! Save error: {}", e);
                            log::error!("Failed to save PNG: {}", e);
                        }
                    }
                }
                None => {
                    self.status_message = "! Invalid frame buffer dimensions".into();
                }
            }
        } else {
            self.status_message = "! No frame to capture (wait for decode)".into();
        }
    }
}
