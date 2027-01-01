// SPDX-License-Identifier: AGPL-3.0-or-later

//! H.264 §§7.3.2 and 7.3.3, Annex E. Check headers before decoding pixels.

use super::{NalUnit, NalUnitType, codec_error, invalid, unsupported};
use h264r_common::{
    bits::BitReader,
    params::{pps::Pps, sps::Sps},
};
use std::io;

pub(super) struct Sequence {
    sps: Sps,
    pps: Pps,
}

impl Sequence {
    pub(super) fn parse(header: &NalUnit<'_>, params: &NalUnit<'_>) -> io::Result<Self> {
        if header.nal_unit_type != NalUnitType::Sps
            || params.nal_unit_type != NalUnitType::Pps
            || header.rbsp.len() > 1024
            || params.rbsp.len() > 1024
        {
            return Err(unsupported());
        }
        let high = match header.rbsp.as_ref() {
            [66, flags, ..] if flags & 0x43 == 0x40 => false,
            [100, 0, ..] => true,
            _ => return Err(unsupported()),
        };
        let info = rust_h264::nal::parse_sps_info(header).map_err(codec_error)?;
        if !info.progressive
            || (
                info.chroma_format,
                info.bit_depth_luma,
                info.bit_depth_chroma,
            ) != (1, 8, 8)
            || !matches!(
                (
                    high,
                    info.width,
                    info.height,
                    info.coded_width,
                    info.coded_height
                ),
                (_, 1920, 1080, 1920, 1088)
                    | (false, 1280, 720, 1280, 720)
                    | (true, 3840, 2160, 3840, 2160)
            )
        {
            return Err(unsupported());
        }
        // SpsInfo exposes a single chroma location. Require explicit agreement
        // between both VUI fields, with no defaulting of missing colour tags.
        let sps = Sps::parse(&header.rbsp).map_err(syntax)?;
        let vui = sps.vui.as_ref().ok_or_else(unsupported)?;
        if sps.max_num_ref_frames != 1
            || sps.scaling_matrix_present
            || sps.gaps_in_frame_num_allowed
            || sps.pic_order_cnt_type != 0
            || sps.crop.top != 0
            || sps.crop.left != 0
            || sps.crop.right != 0
            || (sps.display_width(), sps.display_height()) != (info.width, info.height)
            || vui.sar != Some((1, 1))
            || !vui.video_signal_type_present
            || !vui.colour_description_present
            || vui.video_full_range_flag
            || (
                vui.colour_primaries,
                vui.transfer_characteristics,
                vui.matrix_coefficients,
            ) != (1, 1, 1)
            || vui.chroma_loc != Some((1, 1))
            || vui
                .bitstream_restriction
                .is_some_and(|(reorder, buffer)| reorder != 0 || buffer > 2)
        {
            return Err(unsupported());
        }
        let pps = Pps::parse(&params.rbsp, Some(&sps)).map_err(syntax)?;
        if pps.sps_id != sps.id
            || pps.entropy_coding_mode_flag != high
            || pps.pic_order_present_flag
            || pps.num_ref_idx_l0_default_active_minus1 != 0
            || pps.weighted_pred_flag
            || pps.weighted_bipred_idc != 0
            || pps.redundant_pic_cnt_present_flag
            || pps.transform_8x8_mode_flag != high
            || pps.scaling_lists.is_some()
        {
            return Err(unsupported());
        }
        Ok(Self { sps, pps })
    }

    pub(super) fn dimensions(&self) -> (usize, usize) {
        (
            self.sps.display_width() as usize,
            self.sps.display_height() as usize,
        )
    }

    pub(super) fn check_slice(&self, unit: &NalUnit<'_>, index: usize) -> io::Result<()> {
        let idr = index == 0;
        let mut bits = BitReader::new(&unit.rbsp);
        let first = bits.read_ue("first_mb_in_slice").map_err(syntax)?;
        let kind = bits.read_ue("slice_type").map_err(syntax)?;
        if first != 0
            || !matches!(
                (idr, unit.nal_unit_type, kind),
                (true, NalUnitType::SliceIdr, 2 | 7) | (false, NalUnitType::Slice, 0 | 5)
            )
        {
            return Err(unsupported());
        }
        if bits.read_ue("pic_parameter_set_id").map_err(syntax)? != u32::from(self.pps.id)
            || bits
                .read_bits(self.sps.log2_max_frame_num_minus4 + 4, "frame_num")
                .map_err(syntax)?
                != index as u32
        {
            return Err(invalid());
        }
        if idr && bits.read_ue("idr_pic_id").map_err(syntax)? > 65535 {
            return Err(invalid());
        }
        let poc = bits
            .read_bits(
                self.sps.log2_max_pic_order_cnt_lsb_minus4 + 4,
                "pic_order_cnt_lsb",
            )
            .map_err(syntax)?;
        if poc != 2 * index as u32 {
            return Err(invalid());
        }
        if idr {
            bits.read_bit("no_output_of_prior_pics_flag")
                .map_err(syntax)?;
            if bits.read_bit("long_term_reference_flag").map_err(syntax)? {
                return Err(unsupported());
            }
        } else if bits
            .read_bit("num_ref_idx_active_override_flag")
            .map_err(syntax)?
            || bits
                .read_bit("ref_pic_list_modification_flag_l0")
                .map_err(syntax)?
            || bits
                .read_bit("adaptive_ref_pic_marking_mode_flag")
                .map_err(syntax)?
        {
            return Err(unsupported());
        }
        if !idr
            && self.pps.entropy_coding_mode_flag
            && bits.read_ue("cabac_init_idc").map_err(syntax)? > 2
        {
            return Err(invalid());
        }
        let delta = bits.read_se("slice_qp_delta").map_err(syntax)?;
        let qp = 26 + i64::from(self.pps.pic_init_qp_minus26) + i64::from(delta);
        if !(0..=51).contains(&qp) {
            return Err(invalid());
        }
        if self.pps.deblocking_filter_control_present_flag {
            let mode = bits
                .read_ue("disable_deblocking_filter_idc")
                .map_err(syntax)?;
            if mode > 2 {
                return Err(invalid());
            }
            if mode != 1 {
                for field in ["slice_alpha_c0_offset_div2", "slice_beta_offset_div2"] {
                    if !(-6..=6).contains(&bits.read_se(field).map_err(syntax)?) {
                        return Err(invalid());
                    }
                }
            }
        }
        if self.pps.entropy_coding_mode_flag {
            while !bits.is_byte_aligned() {
                if !bits.read_bit("cabac_alignment_one_bit").map_err(syntax)? {
                    return Err(invalid());
                }
            }
            if bits.bits_remaining() < 9 {
                return Err(super::incomplete());
            }
        }
        if !bits.more_rbsp_data() {
            return Err(super::incomplete());
        }
        Ok(())
    }
}

fn syntax(error: h264r_common::Error) -> io::Error {
    let kind = match error {
        h264r_common::Error::UnexpectedEof { .. } => io::ErrorKind::UnexpectedEof,
        h264r_common::Error::Unsupported { .. } => io::ErrorKind::Unsupported,
        _ => io::ErrorKind::InvalidData,
    };
    io::Error::new(kind, error)
}
