//! H.264 Annex-B SPS VUI rewriter for zero-reorder decoding on Windows Media Foundation.
//!
//! Apple VideoToolbox often omits VUI `bitstream_restriction_flag` / `max_num_reorder_frames=0`,
//! causing Microsoft's `CLSID_MSH264_DECODER` (DXVA) to allocate `MaxDpbFrames` (e.g. 11 frames
//! at 2560x1600 Level 5.1) of internal reorder buffering. Patching the SPS VUI to explicitly
//! declare `max_num_reorder_frames = 0` forces immediate 0-frame-delay output without changing
//! any other video parameters (BT.709 / Full Range / resolution / cropping are preserved verbatim).

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn bits_left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.bit_pos)
    }

    fn read_bit(&mut self) -> Option<u8> {
        if self.bit_pos >= self.data.len() * 8 {
            return None;
        }
        let byte = self.data[self.bit_pos / 8];
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Some((byte >> shift) & 1)
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        if n > 32 || self.bits_left() < n {
            return None;
        }
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | u32::from(self.read_bit()?);
        }
        Some(val)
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
        let val = ((code + 1) >> 1) as i32;
        Some(if code & 1 == 1 { val } else { -val })
    }
}

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(64),
            cur: 0,
            bits_in_cur: 0,
        }
    }

    fn write_bit(&mut self, bit: u8) {
        self.cur = (self.cur << 1) | (bit & 1);
        self.bits_in_cur += 1;
        if self.bits_in_cur == 8 {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.bits_in_cur = 0;
        }
    }

    fn write_bits(&mut self, val: u32, n: usize) {
        for i in (0..n).rev() {
            self.write_bit(((val >> i) & 1) as u8);
        }
    }

    fn write_ue(&mut self, val: u32) {
        let v = (val as u64) + 1;
        let bits = 64 - v.leading_zeros() as usize;
        let zeros = bits - 1;
        for _ in 0..zeros {
            self.write_bit(0);
        }
        self.write_bits(v as u32, bits);
    }

    fn copy_bits(&mut self, src: &[u8], start_bit: usize, end_bit: usize) {
        for pos in start_bit..end_bit {
            let b = (src[pos / 8] >> (7 - (pos % 8))) & 1;
            self.write_bit(b);
        }
    }

    fn finish_rbsp(mut self) -> Vec<u8> {
        self.write_bit(1); // rbsp_stop_one_bit
        while self.bits_in_cur != 0 {
            self.write_bit(0);
        }
        self.bytes
    }
}

fn ebsp_to_rbsp(ebsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ebsp.len());
    let mut zeros = 0usize;
    for &b in ebsp {
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    out
}

fn rbsp_to_ebsp(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + 4);
    let mut zeros = 0usize;
    for &b in rbsp {
        if zeros >= 2 && b <= 0x03 {
            out.push(0x03);
            zeros = 0;
        }
        out.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    out
}

fn skip_scaling_list(r: &mut BitReader<'_>, size: usize) -> Option<()> {
    let mut last_scale = 8i32;
    let mut next_scale = 8i32;
    for _ in 0..size {
        if next_scale != 0 {
            let delta = r.read_se()?;
            next_scale = (last_scale + delta + 256) % 256;
        }
        if next_scale != 0 {
            last_scale = next_scale;
        }
    }
    Some(())
}

fn skip_hrd_parameters(r: &mut BitReader<'_>) -> Option<()> {
    let cpb_cnt_minus1 = r.read_ue()? as usize;
    r.read_bits(4)?; // bit_rate_scale
    r.read_bits(4)?; // cpb_size_scale
    for _ in 0..=cpb_cnt_minus1 {
        r.read_ue()?; // bit_rate_value_minus1
        r.read_ue()?; // cpb_size_value_minus1
        r.read_bit()?; // cbr_flag
    }
    r.read_bits(5)?; // initial_cpb_removal_delay_length_minus1
    r.read_bits(5)?; // cpb_removal_delay_length_minus1
    r.read_bits(5)?; // dpb_output_delay_length_minus1
    r.read_bits(5)?; // time_offset_length
    Some(())
}

/// Rewrites a single SPS NALU (including its 1-byte NAL header, without Annex-B start code)
/// to declare `bitstream_restriction_flag = 1`, `max_num_reorder_frames = 0`, and
/// `max_dec_frame_buffering = max(1, max_num_ref_frames)`.
pub fn patch_sps_nalu_zero_reorder(sps_nalu: &[u8]) -> Option<Vec<u8>> {
    if sps_nalu.len() < 4 || (sps_nalu[0] & 0x1F) != 7 {
        return None;
    }
    let header = sps_nalu[0];
    let rbsp = ebsp_to_rbsp(&sps_nalu[1..]);
    let mut r = BitReader::new(&rbsp);

    let profile_idc = r.read_bits(8)? as u8;
    let _constraint_flags = r.read_bits(8)?;
    let _level_idc = r.read_bits(8)?;
    let _sps_id = r.read_ue()?;

    let high_profiles = [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135];
    if high_profiles.contains(&profile_idc) {
        let chroma_format_idc = r.read_ue()?;
        if chroma_format_idc == 3 {
            r.read_bit()?; // separate_colour_plane_flag
        }
        r.read_ue()?; // bit_depth_luma_minus8
        r.read_ue()?; // bit_depth_chroma_minus8
        r.read_bit()?; // qpprime_y_zero_transform_bypass_flag
        if r.read_bit()? == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if r.read_bit()? == 1 {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }

    r.read_ue()?; // log2_max_frame_num_minus4
    let poc_type = r.read_ue()?;
    if poc_type == 0 {
        r.read_ue()?; // log2_max_pic_order_cnt_lsb_minus4
    } else if poc_type == 1 {
        r.read_bit()?; // delta_pic_order_always_zero_flag
        r.read_se()?; // offset_for_non_ref_pic
        r.read_se()?; // offset_for_top_to_bottom_field
        let n = r.read_ue()? as usize;
        for _ in 0..n {
            r.read_se()?;
        }
    }

    let max_num_ref_frames = r.read_ue()?;
    r.read_bit()?; // gaps_in_frame_num_value_allowed_flag
    r.read_ue()?; // pic_width_in_mbs_minus1
    r.read_ue()?; // pic_height_in_map_units_minus1
    let frame_mbs_only = r.read_bit()?;
    if frame_mbs_only == 0 {
        r.read_bit()?; // mb_adaptive_frame_field_flag
    }
    r.read_bit()?; // direct_8x8_inference_flag
    if r.read_bit()? == 1 {
        // frame_cropping
        r.read_ue()?;
        r.read_ue()?;
        r.read_ue()?;
        r.read_ue()?;
    }

    let vui_flag_pos = r.bit_pos;
    let vui_present = r.read_bit()?;
    let mut w = BitWriter::new();

    if vui_present == 0 {
        w.copy_bits(&rbsp, 0, vui_flag_pos);
        w.write_bit(1); // vui_parameters_present_flag = 1
        // 8 absent optional VUI flags:
        // aspect_ratio, overscan, video_signal_type, chroma_loc, timing_info, nal_hrd, vcl_hrd, pic_struct
        w.write_bits(0, 8);
    } else {
        if r.read_bit()? == 1 {
            // aspect_ratio_info_present_flag
            let ar_idc = r.read_bits(8)?;
            if ar_idc == 255 {
                r.read_bits(16)?;
                r.read_bits(16)?;
            }
        }
        if r.read_bit()? == 1 {
            // overscan_info_present_flag
            r.read_bit()?;
        }
        if r.read_bit()? == 1 {
            // video_signal_type_present_flag
            r.read_bits(3)?; // video_format
            r.read_bit()?; // video_full_range_flag
            if r.read_bit()? == 1 {
                // colour_description_present_flag
                r.read_bits(24)?;
            }
        }
        if r.read_bit()? == 1 {
            // chroma_loc_info_present_flag
            r.read_ue()?;
            r.read_ue()?;
        }
        if r.read_bit()? == 1 {
            // timing_info_present_flag
            r.read_bits(32)?;
            r.read_bits(32)?;
            r.read_bit()?;
        }
        let nal_hrd = r.read_bit()?;
        if nal_hrd == 1 {
            skip_hrd_parameters(&mut r)?;
        }
        let vcl_hrd = r.read_bit()?;
        if vcl_hrd == 1 {
            skip_hrd_parameters(&mut r)?;
        }
        if nal_hrd == 1 || vcl_hrd == 1 {
            r.read_bit()?; // low_delay_hrd_flag
        }
        r.read_bit()?; // pic_struct_present_flag

        let restriction_flag_pos = r.bit_pos;
        w.copy_bits(&rbsp, 0, restriction_flag_pos);
    }

    // bitstream_restriction_flag = 1 with max_num_reorder_frames = 0
    w.write_bit(1); // bitstream_restriction_flag
    w.write_bit(1); // motion_vectors_over_pic_boundaries_flag
    w.write_ue(0); // max_bytes_per_pic_denom
    w.write_ue(0); // max_bits_per_mb_denom
    w.write_ue(16); // log2_max_mv_length_horizontal
    w.write_ue(16); // log2_max_mv_length_vertical
    w.write_ue(0); // max_num_reorder_frames = 0 (ZERO REORDER BUFFER!)
    w.write_ue(max_num_ref_frames.max(1)); // max_dec_frame_buffering

    let new_rbsp = w.finish_rbsp();
    let new_ebsp = rbsp_to_ebsp(&new_rbsp);

    let mut out = Vec::with_capacity(1 + new_ebsp.len());
    out.push(header);
    out.extend_from_slice(&new_ebsp);
    Some(out)
}

/// Scans an Annex-B H.264 access unit and rewrites any SPS NALU (type 7) in-place into a new
/// buffer declaring `max_num_reorder_frames = 0`. Returns `None` if no SPS NALU was present.
pub fn patch_annexb_sps_zero_reorder(annexb: &[u8]) -> Option<Vec<u8>> {
    // Fast path: locate start codes and check if any NALU is type 7 (SPS).
    let mut nalus: Vec<(usize, usize, usize)> = Vec::new(); // (start_code_pos, payload_pos, end_pos)
    let mut i = 0usize;
    while i + 3 < annexb.len() {
        let sc_len = if annexb[i] == 0 && annexb[i + 1] == 0 && annexb[i + 2] == 1 {
            3
        } else if i + 4 <= annexb.len()
            && annexb[i] == 0
            && annexb[i + 1] == 0
            && annexb[i + 2] == 0
            && annexb[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        if let Some(last) = nalus.last_mut() {
            last.2 = i;
        }
        nalus.push((i, i + sc_len, annexb.len()));
        i += sc_len;
    }

    let has_sps = nalus
        .iter()
        .any(|&(_, p, e)| p < e && (annexb[p] & 0x1F) == 7);
    if !has_sps {
        return None;
    }

    let mut out = Vec::with_capacity(annexb.len() + 16);
    for &(sc, payload, end) in &nalus {
        out.extend_from_slice(&annexb[sc..payload]);
        let nalu = &annexb[payload..end];
        if !nalu.is_empty() && (nalu[0] & 0x1F) == 7 {
            if let Some(patched) = patch_sps_nalu_zero_reorder(nalu) {
                out.extend_from_slice(&patched);
                continue;
            }
        }
        out.extend_from_slice(nalu);
    }
    Some(out)
}

pub fn extract_sps_hex(annexb: &[u8]) -> Option<String> {
    let mut i = 0usize;
    while i + 3 < annexb.len() {
        let sc_len = if annexb[i] == 0 && annexb[i + 1] == 0 && annexb[i + 2] == 1 {
            3
        } else if i + 4 <= annexb.len()
            && annexb[i] == 0
            && annexb[i + 1] == 0
            && annexb[i + 2] == 0
            && annexb[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        let payload = i + sc_len;
        let mut end = annexb.len();
        let mut j = payload;
        while j + 3 < annexb.len() {
            if annexb[j] == 0 && annexb[j + 1] == 0 && (annexb[j + 2] == 1 || (annexb[j + 2] == 0 && annexb[j + 3] == 1)) {
                end = j;
                break;
            }
            j += 1;
        }
        if payload < end && (annexb[payload] & 0x1F) == 7 {
            return Some(
                annexb[payload..end]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
        i = end;
    }
    None
}

#[cfg(test)]
pub(crate) fn strip_annexb_sps_vui_for_test(annexb: &[u8]) -> Vec<u8> {
    // Helper to simulate Apple VideoToolbox SPS with bitstream_restriction_flag = 0.
    let mut nalus: Vec<(usize, usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i + 3 < annexb.len() {
        let sc_len = if annexb[i] == 0 && annexb[i + 1] == 0 && annexb[i + 2] == 1 {
            3
        } else if i + 4 <= annexb.len()
            && annexb[i] == 0
            && annexb[i + 1] == 0
            && annexb[i + 2] == 0
            && annexb[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        if let Some(last) = nalus.last_mut() {
            last.2 = i;
        }
        nalus.push((i, i + sc_len, annexb.len()));
        i += sc_len;
    }
    let mut out = Vec::with_capacity(annexb.len());
    for &(sc, payload, end) in &nalus {
        out.extend_from_slice(&annexb[sc..payload]);
        let nalu = &annexb[payload..end];
        if !nalu.is_empty() && (nalu[0] & 0x1F) == 7 {
            if let Some(stripped) = strip_sps_vui(nalu) {
                out.extend_from_slice(&stripped);
                continue;
            }
        }
        out.extend_from_slice(nalu);
    }
    out
}

#[cfg(test)]
fn strip_sps_vui(sps_nalu: &[u8]) -> Option<Vec<u8>> {
    let header = sps_nalu[0];
    let rbsp = ebsp_to_rbsp(&sps_nalu[1..]);
    let mut r = BitReader::new(&rbsp);
    let profile_idc = r.read_bits(8)? as u8;
    let _ = r.read_bits(8)?;
    let _ = r.read_bits(8)?;
    let _ = r.read_ue()?;
    let high_profiles = [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135];
    if high_profiles.contains(&profile_idc) {
        let cf = r.read_ue()?;
        if cf == 3 {
            r.read_bit()?;
        }
        r.read_ue()?;
        r.read_ue()?;
        r.read_bit()?;
        if r.read_bit()? == 1 {
            let count = if cf != 3 { 8 } else { 12 };
            for i in 0..count {
                if r.read_bit()? == 1 {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    r.read_ue()?;
    let poc = r.read_ue()?;
    if poc == 0 {
        r.read_ue()?;
    } else if poc == 1 {
        r.read_bit()?;
        r.read_se()?;
        r.read_se()?;
        let n = r.read_ue()? as usize;
        for _ in 0..n {
            r.read_se()?;
        }
    }
    r.read_ue()?;
    r.read_bit()?;
    r.read_ue()?;
    r.read_ue()?;
    if r.read_bit()? == 0 {
        r.read_bit()?;
    }
    r.read_bit()?;
    if r.read_bit()? == 1 {
        for _ in 0..4 {
            r.read_ue()?;
        }
    }
    let vui_flag_pos = r.bit_pos;
    let mut w = BitWriter::new();
    w.copy_bits(&rbsp, 0, vui_flag_pos);
    w.write_bit(0); // vui_parameters_present_flag = 0
    let new_ebsp = rbsp_to_ebsp(&w.finish_rbsp());
    let mut out = Vec::with_capacity(1 + new_ebsp.len());
    out.push(header);
    out.extend_from_slice(&new_ebsp);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_real_apple_videotoolbox_2560x1600_sps() {
        // Real SPS captured from Apple VideoToolbox 2560x1600 Level 5.1 Baseline_AutoLevel
        let apple_sps: [u8; 21] = [
            0x67, 0x42, 0xc0, 0x33, 0x95, 0x90, 0x02, 0x80, 0x0c, 0x9b, 0x01, 0x6c, 0x80, 0x00,
            0x01, 0xf4, 0x00, 0x00, 0x75, 0x30, 0x42,
        ];
        let patched = patch_sps_nalu_zero_reorder(&apple_sps).expect("must patch Apple SPS");
        assert_eq!(patched[0], 0x67);
        assert_eq!(patched[1], 0x42);
        assert_eq!(patched[2], 0xc0);
        assert_eq!(patched[3], 0x33);
        // Preserves VUI color + timing prefix and appends bitstream_restriction_flag=1 + max_num_reorder_frames=0
        assert!(patched.len() > apple_sps.len());
        // Idempotent when patched a second time
        let patched_twice = patch_sps_nalu_zero_reorder(&patched).expect("must re-patch cleanly");
        assert_eq!(patched, patched_twice);
    }
}
