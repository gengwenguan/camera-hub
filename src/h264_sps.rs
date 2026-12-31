//! Minimal Annex-B H.264 SPS dimension parser and dynamic aspect-ratio geometry helper.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameGeometry {
    pub source_width: u32,
    pub source_height: u32,
    pub scaled_width: u32,
    pub scaled_height: u32,
}

impl FrameGeometry {
    pub fn default_vga() -> Self {
        Self::from_source(640, 480, 416)
    }

    pub fn from_source(width: u32, height: u32, input_size: u32) -> Self {
        let source_width = width.clamp(16, 8192);
        let source_height = height.clamp(16, 8192);
        let max_side = source_width.max(source_height) as f32;
        let scale = input_size as f32 / max_side;
        let scaled_width = even_clamped((source_width as f32 * scale).round() as u32, input_size);
        let scaled_height = even_clamped((source_height as f32 * scale).round() as u32, input_size);
        Self {
            source_width,
            source_height,
            scaled_width,
            scaled_height,
        }
    }

    pub fn pad_filter(&self, input_size: u32) -> String {
        format!(
            "scale={}:{},pad={input_size}:{input_size}:0:0:color=0x727272",
            self.scaled_width, self.scaled_height
        )
    }
}

fn even_clamped(value: u32, max: u32) -> u32 {
    let even = (value / 2) * 2;
    even.clamp(2, max)
}

/// Extract the first H.264 SPS NAL (type 7) from an Annex-B access unit and return cropped `(width, height)`.
pub fn parse_sps_dimensions(access_unit: &[u8]) -> Option<(u32, u32)> {
    let mut i = 0usize;
    let len = access_unit.len();
    while i + 3 < len {
        let (start_code_len, nal_start) = if access_unit[i] == 0
            && access_unit[i + 1] == 0
            && access_unit[i + 2] == 1
        {
            (3, i + 3)
        } else if i + 4 < len
            && access_unit[i] == 0
            && access_unit[i + 1] == 0
            && access_unit[i + 2] == 0
            && access_unit[i + 3] == 1
        {
            (4, i + 4)
        } else {
            i += 1;
            continue;
        };
        let mut nal_end = len;
        let mut j = nal_start;
        while j + 3 <= len {
            if access_unit[j] == 0
                && access_unit[j + 1] == 0
                && (access_unit[j + 2] == 1
                    || (j + 4 <= len && access_unit[j + 2] == 0 && access_unit[j + 3] == 1))
            {
                nal_end = j;
                break;
            }
            j += 1;
        }
        let nal = &access_unit[nal_start..nal_end];
        if let Some(&header) = nal.first()
            && (header & 0x1f) == 7
            && let Some(dims) = decode_sps_rbsp(&nal[1..])
        {
            return Some(dims);
        }
        i += start_code_len;
        if i < nal_end {
            i = nal_end;
        }
    }
    None
}

fn strip_emulation_prevention(nal_body: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(nal_body.len());
    let mut zeros = 0u8;
    for &byte in nal_body {
        if zeros >= 2 && byte == 0x03 {
            zeros = 0;
            continue;
        }
        rbsp.push(byte);
        if byte == 0 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
    }
    rbsp
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit_pos / 8;
        let bit_idx = 7 - (self.bit_pos % 8);
        let byte = *self.data.get(byte_idx)?;
        self.bit_pos += 1;
        Some(u32::from((byte >> bit_idx) & 1))
    }

    fn read_bits(&mut self, count: usize) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.read_bit()?;
        }
        Some(value)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros)?;
        Some((1u32 << zeros) - 1 + suffix)
    }

    fn read_se(&mut self) -> Option<i32> {
        let code = self.read_ue()?;
        let magnitude = ((code + 1) / 2) as i32;
        if code & 1 == 0 {
            Some(-magnitude)
        } else {
            Some(magnitude)
        }
    }
}

fn skip_scaling_list(reader: &mut BitReader<'_>, size: usize) -> Option<()> {
    let mut last_scale = 8i32;
    let mut next_scale = 8i32;
    for _ in 0..size {
        if next_scale != 0 {
            let delta = reader.read_se()?;
            next_scale = (last_scale + delta + 256) % 256;
        }
        if next_scale != 0 {
            last_scale = next_scale;
        }
    }
    Some(())
}

fn decode_sps_rbsp(nal_body: &[u8]) -> Option<(u32, u32)> {
    let rbsp = strip_emulation_prevention(nal_body);
    let mut r = BitReader::new(&rbsp);
    let profile_idc = r.read_bits(8)?;
    let _constraint_flags = r.read_bits(8)?;
    let _level_idc = r.read_bits(8)?;
    let _seq_parameter_set_id = r.read_ue()?;

    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane_flag = 0u32;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = r.read_ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane_flag = r.read_bit()?;
        }
        let _bit_depth_luma_minus8 = r.read_ue()?;
        let _bit_depth_chroma_minus8 = r.read_ue()?;
        let _qpprime_y_zero_transform_bypass_flag = r.read_bit()?;
        let seq_scaling_matrix_present_flag = r.read_bit()?;
        if seq_scaling_matrix_present_flag == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if r.read_bit()? == 1 {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }

    let _log2_max_frame_num_minus4 = r.read_ue()?;
    let pic_order_cnt_type = r.read_ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_pic_order_cnt_lsb_minus4 = r.read_ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero_flag = r.read_bit()?;
        let _offset_for_non_ref_pic = r.read_se()?;
        let _offset_for_top_to_bottom_field = r.read_se()?;
        let num_ref_frames_in_poc_cycle = r.read_ue()?;
        if num_ref_frames_in_poc_cycle > 256 {
            return None;
        }
        for _ in 0..num_ref_frames_in_poc_cycle {
            let _ = r.read_se()?;
        }
    }

    let _max_num_ref_frames = r.read_ue()?;
    let _gaps_in_frame_num_allowed = r.read_bit()?;
    let pic_width_in_mbs_minus1 = r.read_ue()?;
    let pic_height_in_map_units_minus1 = r.read_ue()?;
    let frame_mbs_only_flag = r.read_bit()?;
    if frame_mbs_only_flag == 0 {
        let _mb_adaptive_frame_field_flag = r.read_bit()?;
    }
    let _direct_8x8_inference_flag = r.read_bit()?;
    let frame_cropping_flag = r.read_bit()?;
    let (crop_left, crop_right, crop_top, crop_bottom) = if frame_cropping_flag == 1 {
        (r.read_ue()?, r.read_ue()?, r.read_ue()?, r.read_ue()?)
    } else {
        (0, 0, 0, 0)
    };

    let (crop_unit_x, crop_unit_y) = if separate_colour_plane_flag == 1 || chroma_format_idc == 0 {
        (1, 2 - frame_mbs_only_flag)
    } else {
        let sub_width_c = if chroma_format_idc == 3 { 1 } else { 2 };
        let sub_height_c = if chroma_format_idc == 1 { 2 } else { 1 };
        (sub_width_c, sub_height_c * (2 - frame_mbs_only_flag))
    };

    let raw_width = pic_width_in_mbs_minus1.checked_add(1)?.checked_mul(16)?;
    let raw_height = pic_height_in_map_units_minus1
        .checked_add(1)?
        .checked_mul(16)?
        .checked_mul(2 - frame_mbs_only_flag)?;
    let width = raw_width.checked_sub((crop_left + crop_right).checked_mul(crop_unit_x)?)?;
    let height = raw_height.checked_sub((crop_top + crop_bottom).checked_mul(crop_unit_y)?)?;
    if !(16..=8192).contains(&width) || !(16..=8192).contains(&height) {
        return None;
    }
    Some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BitWriter {
        bytes: Vec<u8>,
        cur: u8,
        bits: u8,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur: 0,
                bits: 0,
            }
        }
        fn write_bit(&mut self, bit: u32) {
            self.cur = (self.cur << 1) | ((bit & 1) as u8);
            self.bits += 1;
            if self.bits == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits = 0;
            }
        }
        fn write_bits(&mut self, val: u32, count: usize) {
            for i in (0..count).rev() {
                self.write_bit((val >> i) & 1);
            }
        }
        fn write_ue(&mut self, val: u32) {
            let code = val + 1;
            let len = 32 - code.leading_zeros() as usize;
            for _ in 0..len - 1 {
                self.write_bit(0);
            }
            self.write_bits(code, len);
        }
        fn finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                self.cur <<= 8 - self.bits;
                self.bytes.push(self.cur);
            }
            self.bytes
        }
    }

    fn build_sps_au(
        profile: u32,
        w_mbs: u32,
        h_mbs: u32,
        crop: Option<(u32, u32, u32, u32)>,
    ) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.write_bits(profile, 8);
        bw.write_bits(0, 8);
        bw.write_bits(40, 8);
        bw.write_ue(0); // sps_id
        if profile == 100 {
            bw.write_ue(1); // chroma 4:2:0
            bw.write_ue(0); // bit_depth_luma
            bw.write_ue(0); // bit_depth_chroma
            bw.write_bit(0); // qpprime
            bw.write_bit(0); // scaling_matrix
        }
        bw.write_ue(0); // log2_max_frame_num_minus4
        bw.write_ue(0); // pic_order_cnt_type
        bw.write_ue(0); // log2_max_poc_lsb_minus4
        bw.write_ue(1); // max_num_ref_frames
        bw.write_bit(0); // gaps
        bw.write_ue(w_mbs - 1);
        bw.write_ue(h_mbs - 1);
        bw.write_bit(1); // frame_mbs_only_flag
        bw.write_bit(1); // direct_8x8_inference
        if let Some((l, r, t, b)) = crop {
            bw.write_bit(1);
            bw.write_ue(l);
            bw.write_ue(r);
            bw.write_ue(t);
            bw.write_ue(b);
        } else {
            bw.write_bit(0);
        }
        bw.write_bit(0); // vui
        let mut au = vec![0, 0, 0, 1, 0x67];
        au.extend(bw.finish());
        au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
        au
    }

    #[test]
    fn parses_vga_hd_and_cropped_fhd_sps() {
        assert_eq!(
            parse_sps_dimensions(&build_sps_au(66, 40, 30, None)),
            Some((640, 480))
        );
        assert_eq!(
            parse_sps_dimensions(&build_sps_au(77, 80, 45, None)),
            Some((1280, 720))
        );
        // 1920x1088 cropped by 4 units bottom (4 * 2 = 8px) -> 1920x1080
        assert_eq!(
            parse_sps_dimensions(&build_sps_au(100, 120, 68, Some((0, 0, 0, 4)))),
            Some((1920, 1080))
        );
    }

    #[test]
    fn computes_aspect_preserving_geometry() {
        let vga = FrameGeometry::from_source(640, 480, 416);
        assert_eq!((vga.scaled_width, vga.scaled_height), (416, 312));
        let hd = FrameGeometry::from_source(1280, 720, 416);
        assert_eq!((hd.scaled_width, hd.scaled_height), (416, 234));
        let portrait = FrameGeometry::from_source(720, 1280, 416);
        assert_eq!((portrait.scaled_width, portrait.scaled_height), (234, 416));
    }
}
