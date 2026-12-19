//! Low-latency H.264 encoding for the managed desktop capture.
//!
//! The capture pipeline owns damage detection and produces RGB frames. This
//! module keeps the encoder beside that pipeline so the private desktop-agent
//! socket carries compressed frames instead of raw megapixel bitmaps.

use openh264::OpenH264API;
use openh264::Timestamp;
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, Level,
    Profile, QpRange, RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::{RgbSliceU8, YUVBuffer};
use std::time::Instant;

use super::{HEIGHT, WIDTH};

pub(super) const VIDEO_FPS: u32 = 30;
pub(super) const DEFAULT_VIDEO_BITRATE: u32 = 1_500_000;
pub(super) const MIN_VIDEO_BITRATE: u32 = 300_000;
pub(super) const MAX_VIDEO_BITRATE: u32 = 4_000_000;

pub(super) fn clamp_bitrate(requested: Option<u64>) -> u32 {
    match requested {
        Some(bitrate) if bitrate >= u64::from(MAX_VIDEO_BITRATE) => MAX_VIDEO_BITRATE,
        Some(bitrate) => (bitrate as u32).max(MIN_VIDEO_BITRATE),
        None => DEFAULT_VIDEO_BITRATE,
    }
}

pub(super) struct EncodedVideoFrame {
    pub(super) bitstream: Vec<u8>,
    pub(super) keyframe: bool,
    pub(super) skipped: bool,
    pub(super) encode_ms: u64,
}

pub(super) struct H264Encoder {
    encoder: Encoder,
    yuv: YUVBuffer,
    bitrate: u32,
    initialized: bool,
}

impl H264Encoder {
    pub(super) fn new(bitrate: u32) -> Result<Self, String> {
        Ok(Self {
            encoder: make_encoder(bitrate)?,
            yuv: YUVBuffer::new(WIDTH as usize, HEIGHT as usize),
            bitrate,
            initialized: false,
        })
    }

    pub(super) fn encode(
        &mut self,
        rgb: &[u8],
        timestamp_ms: u64,
        bitrate: u32,
        force_keyframe: bool,
    ) -> Result<EncodedVideoFrame, String> {
        if rgb.len() != (WIDTH * HEIGHT * 3) as usize {
            return Err("Desktop video frame had an unexpected RGB length".into());
        }
        if bitrate != self.bitrate {
            // The safe OpenH264 wrapper does not expose the bitrate SetOption.
            // Reinitializing starts a clean reference chain with an IDR, which
            // is preferable to changing rate control behind the decoder's back.
            self.encoder = make_encoder(bitrate)?;
            self.bitrate = bitrate;
            self.initialized = false;
        } else if force_keyframe && self.initialized {
            self.encoder.force_intra_frame();
        }

        let started = Instant::now();
        let rgb = RgbSliceU8::new(rgb, (WIDTH as usize, HEIGHT as usize));
        self.yuv.read_rgb8(rgb);
        let encoded = self
            .encoder
            .encode_at(&self.yuv, Timestamp::from_millis(timestamp_ms))
            .map_err(|error| format!("Desktop H.264 encode failed: {error}"))?;
        self.initialized = true;
        let frame_type = encoded.frame_type();
        Ok(EncodedVideoFrame {
            bitstream: encoded.to_vec(),
            keyframe: matches!(frame_type, FrameType::IDR),
            skipped: matches!(frame_type, FrameType::Skip) || encoded.num_layers() == 0,
            encode_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        })
    }
}

fn encoder_thread_count() -> u16 {
    std::thread::available_parallelism()
        .map(|count| count.get().min(4) as u16)
        .unwrap_or(1)
}

fn make_encoder(bitrate: u32) -> Result<Encoder, String> {
    let threads = encoder_thread_count();
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(bitrate))
        .max_frame_rate(FrameRate::from_hz(VIDEO_FPS as f32))
        .rate_control_mode(RateControlMode::Bitrate)
        .usage_type(UsageType::ScreenContentRealTime)
        .profile(Profile::Baseline)
        .level(Level::Level_3_2)
        .complexity(Complexity::Low)
        .qp(QpRange::new(18, 42))
        // Capture-level damage detection already suppresses identical frames.
        // Encoder-level frame skipping lets bitrate control shed bits under
        // congestion; callers must treat an empty access unit as unencoded and
        // retry that same screen rather than advancing their damage cursor.
        .skip_frames(true)
        .scene_change_detect(true)
        .adaptive_quantization(false)
        .background_detection(false)
        .intra_frame_period(IntraFramePeriod::from_num_frames(VIDEO_FPS * 4))
        .num_threads(threads)
        .vui(VuiConfig::bt601());
    let config = if threads > 1 {
        config.max_slice_len(64 * 1024)
    } else {
        config
    };
    Encoder::with_api_config(OpenH264API::from_source(), config)
        .map_err(|error| format!("Desktop H.264 encoder unavailable: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal_types_annex_b(bytes: &[u8]) -> Vec<u8> {
        let mut types = Vec::new();
        let mut index = 0;
        while index + 3 < bytes.len() {
            let (start, header) =
                if bytes[index] == 0 && bytes[index + 1] == 0 && bytes[index + 2] == 1 {
                    (3, index + 3)
                } else if index + 4 < bytes.len()
                    && bytes[index] == 0
                    && bytes[index + 1] == 0
                    && bytes[index + 2] == 0
                    && bytes[index + 3] == 1
                {
                    (4, index + 4)
                } else {
                    (0, 0)
                };
            if start == 0 {
                index += 1;
                continue;
            }
            if header < bytes.len() {
                types.push(bytes[header] & 0x1f);
            }
            index = header.max(index + start);
        }
        types
    }

    fn rgb(fill: u8) -> Vec<u8> {
        vec![fill; (WIDTH * HEIGHT * 3) as usize]
    }

    #[test]
    fn bitrate_is_bounded_for_realtime_screen_sharing() {
        assert_eq!(clamp_bitrate(None), DEFAULT_VIDEO_BITRATE);
        assert_eq!(clamp_bitrate(Some(1)), MIN_VIDEO_BITRATE);
        assert_eq!(clamp_bitrate(Some(u64::MAX)), MAX_VIDEO_BITRATE);
    }

    #[test]
    fn encoder_emits_annex_b_parameter_sets_and_an_idr() {
        let mut encoder = H264Encoder::new(DEFAULT_VIDEO_BITRATE).unwrap();
        let frame = encoder
            .encode(&rgb(32), 0, DEFAULT_VIDEO_BITRATE, true)
            .unwrap();
        assert!(
            frame.keyframe,
            "first frame type must decode without history"
        );
        assert!(!frame.skipped);
        let types = nal_types_annex_b(&frame.bitstream);
        assert!(types.contains(&7), "missing SPS in {types:?}");
        assert!(types.contains(&8), "missing PPS in {types:?}");
        assert!(types.contains(&5), "missing IDR slice in {types:?}");
        assert!(
            frame
                .bitstream
                .windows(4)
                .any(|window| window == [0x67, 0x42, 0xc0, 0x20]),
            "SPS must carry the expected profile, constraint flags, and level 3.2"
        );
    }

    #[test]
    fn forced_keyframes_restart_the_reference_chain() {
        let mut encoder = H264Encoder::new(DEFAULT_VIDEO_BITRATE).unwrap();
        let first = encoder
            .encode(&rgb(32), 0, DEFAULT_VIDEO_BITRATE, true)
            .unwrap();
        assert!(first.keyframe);
        let mut changing = rgb(32);
        changing[0] = 200;
        let second = encoder
            .encode(&changing, 33, DEFAULT_VIDEO_BITRATE, true)
            .unwrap();
        assert!(
            second.keyframe,
            "forced frame must not reference prior video"
        );
        let types = nal_types_annex_b(&second.bitstream);
        assert!(types.contains(&7), "forced keyframe is missing SPS");
        assert!(types.contains(&8), "forced keyframe is missing PPS");
        assert!(
            types.contains(&5),
            "forced keyframe is missing an IDR slice"
        );
    }

    #[test]
    fn bitrate_reinitialization_starts_a_new_keyframe_chain() {
        let mut encoder = H264Encoder::new(DEFAULT_VIDEO_BITRATE).unwrap();
        assert!(
            encoder
                .encode(&rgb(32), 0, DEFAULT_VIDEO_BITRATE, false)
                .unwrap()
                .keyframe
        );
        let mut changed = rgb(32);
        changed[17] = 240;
        let adapted = encoder
            .encode(&changed, 33, MIN_VIDEO_BITRATE, false)
            .unwrap();
        assert!(
            adapted.keyframe,
            "a bitrate-created encoder must not reference the old chain"
        );
        assert!(nal_types_annex_b(&adapted.bitstream).contains(&5));
    }

    #[test]
    fn invalid_rgb_length_is_an_error_instead_of_a_panic() {
        let mut encoder = H264Encoder::new(DEFAULT_VIDEO_BITRATE).unwrap();
        assert!(
            encoder
                .encode(&[0; 12], 0, DEFAULT_VIDEO_BITRATE, false)
                .is_err()
        );
    }

    #[test]
    fn encoded_primary_colors_decode_in_rgb_channel_order() {
        for (red, green, blue, channel) in
            [(255u8, 0u8, 0u8, 0usize), (0, 255, 0, 1), (0, 0, 255, 2)]
        {
            let mut encoder = H264Encoder::new(DEFAULT_VIDEO_BITRATE).unwrap();
            let rgb = [red, green, blue].repeat((WIDTH * HEIGHT) as usize);
            let encoded = encoder
                .encode(&rgb, 0, DEFAULT_VIDEO_BITRATE, true)
                .unwrap();
            let mut decoder = openh264::decoder::Decoder::new().unwrap();
            let mut decoded_rgb = None;
            for nal in openh264::nal_units(&encoded.bitstream) {
                if let Some(frame) = decoder.decode(nal).unwrap() {
                    let mut pixels = vec![0; (WIDTH * HEIGHT * 3) as usize];
                    frame.write_rgb8(&mut pixels);
                    decoded_rgb = Some(pixels);
                    break;
                }
            }
            let decoded_rgb = decoded_rgb.expect("solid-color keyframe must decode");
            let first = &decoded_rgb[..3];
            assert!(
                first[channel] > 150,
                "dominant channel must survive: color ({red},{green},{blue}) decoded as {first:?}"
            );
            for (index, value) in first.iter().enumerate() {
                if index != channel {
                    assert!(
                        *value < 90,
                        "swapped channel leakage: color ({red},{green},{blue}) decoded as {first:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn encoded_reference_chain_decodes_without_prior_decoder_state() {
        let mut encoder = H264Encoder::new(DEFAULT_VIDEO_BITRATE).unwrap();
        let first = encoder
            .encode(&rgb(32), 0, DEFAULT_VIDEO_BITRATE, true)
            .unwrap();
        let mut changed = rgb(32);
        changed[29] = 220;
        let second = encoder
            .encode(&changed, 33, DEFAULT_VIDEO_BITRATE, false)
            .unwrap();

        let mut decoder = openh264::decoder::Decoder::new().unwrap();
        let mut decoded_frames = 0;
        for bitstream in [&first.bitstream, &second.bitstream] {
            for nal in openh264::nal_units(bitstream) {
                if decoder.decode(nal).unwrap().is_some() {
                    decoded_frames += 1;
                }
            }
        }
        assert_eq!(
            decoded_frames, 2,
            "the IDR and following predicted frame must both decode"
        );
    }
}
