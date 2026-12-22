use crate::first_pass::read_bits::{Bitreader, DemoParserError};
use crate::second_pass::decoder::Decoder::*;
use crate::second_pass::variants::Variant;
use ahash::AHashMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Decoder {
    QuantalizedFloatDecoder(u8),
    VectorNormalDecoder,
    VectorNoscaleDecoder,
    VectorFloatCoordDecoder,
    Unsigned64Decoder,
    CentityHandleDecoder,
    NoscaleDecoder,
    BooleanDecoder,
    StringDecoder,
    SignedDecoder,
    UnsignedDecoder,
    ComponentDecoder,
    FloatCoordDecoder,
    FloatSimulationTimeDecoder,
    Fixed64Decoder,
    Fixed8Decoder,
    Fixed8SignedDecoder,
    Fixed8Unsigned64Decoder,
    QanglePitchYawDecoder,
    Qangle3Decoder(u8),
    QangleVarDecoder,
    BaseDecoder,
    AmmoDecoder,
    QanglePresDecoder,
    PolymorphicPointerDecoder,
    BinaryBlockDecoder,
}
#[derive(Debug, Clone)]
pub struct QfMapper {
    pub idx: u32,
    pub map: AHashMap<u32, QuantalizedFloat>,
}
impl<'a> Bitreader<'a> {
    #[inline(always)]
    pub fn decode(&mut self, decoder: &Decoder, qf_map: &QfMapper) -> Result<Variant, DemoParserError> {
        match decoder {
            NoscaleDecoder => Ok(Variant::F32(f32::from_bits(self.read_nbits(32)?))),
            FloatSimulationTimeDecoder => Ok(Variant::F32(self.decode_simul_time()?)),
            UnsignedDecoder => Ok(Variant::U32(self.read_varint()?)),
            QuantalizedFloatDecoder(qf_idx) => Ok(self.decode_qfloat(*qf_idx, qf_map)?),
            Qangle3Decoder(bits) => Ok(Variant::VecXYZ(self.decode_qangle_all_3(*bits)?)),
            SignedDecoder => Ok(Variant::I32(self.read_varint32()?)),
            VectorNoscaleDecoder => Ok(Variant::VecXYZ(self.decode_vector_noscale()?)),
            BooleanDecoder => Ok(Variant::Bool(self.read_boolean()?)),
            BaseDecoder => Ok(Variant::U32(self.read_varint()?)),
            CentityHandleDecoder => Ok(Variant::U32(self.read_varint()?)),
            ComponentDecoder => Ok(Variant::Bool(self.read_boolean()?)),
            FloatCoordDecoder => Ok(Variant::F32(self.read_bit_coord()?)),
            StringDecoder => Ok(Variant::String(self.read_string()?)),
            QanglePitchYawDecoder => Ok(Variant::VecXYZ(self.decode_qangle_pitch_yaw()?)),
            QangleVarDecoder => Ok(Variant::VecXYZ(self.decode_qangle_variant()?)),
            VectorNormalDecoder => Ok(Variant::VecXYZ(self.decode_normal_vec()?)),
            Unsigned64Decoder => Ok(Variant::U64(self.read_varint_u_64()?)),
            Fixed64Decoder => Ok(Variant::U64(self.decode_uint64()?)),
            // "fixed8" encoder: one raw byte instead of a varint. Each variant keeps the
            // Variant type the field had before it got the encoder.
            Fixed8Decoder => Ok(Variant::U32(self.read_nbits(8)?)),
            Fixed8SignedDecoder => Ok(Variant::I32(self.read_nbits(8)? as u8 as i8 as i32)),
            Fixed8Unsigned64Decoder => Ok(Variant::U64(self.read_nbits(8)? as u64)),
            VectorFloatCoordDecoder => Ok(Variant::VecXYZ(self.decode_vector_float_coord()?)),
            AmmoDecoder => Ok(Variant::U32(self.decode_ammo()?)),
            QanglePresDecoder => Ok(Variant::VecXYZ(self.decode_qangle_variant_pres()?)),
            PolymorphicPointerDecoder => Ok(Variant::Bool(self.decode_poly()?.0)),
            BinaryBlockDecoder => Ok(Variant::String(self.decode_binary_block()?)),
        }
    }

    /// Bit width of a value with this decoder, if it is the same for every value.
    #[inline(always)]
    pub fn fixed_bits(decoder: &Decoder, qf_map: &QfMapper) -> Option<u32> {
        match decoder {
            NoscaleDecoder => Some(32),
            VectorNoscaleDecoder => Some(96),
            BooleanDecoder | ComponentDecoder => Some(1),
            Fixed8Decoder | Fixed8SignedDecoder | Fixed8Unsigned64Decoder => Some(8),
            Fixed64Decoder => Some(64),
            Qangle3Decoder(bits) => Some(3 * *bits as u32),
            QuantalizedFloatDecoder(idx) => qf_map.map.get(&(*idx as u32)).and_then(|qf| qf.fixed_bits()),
            _ => None,
        }
    }
    /// Advance past one value without building a `Variant` (no allocation for strings/blobs).
    #[inline(always)]
    pub fn skip_value(&mut self, decoder: &Decoder, qf_map: &QfMapper) -> Result<(), DemoParserError> {
        match decoder {
            NoscaleDecoder => self.skip(32),
            VectorNoscaleDecoder => self.skip(96),
            BooleanDecoder | ComponentDecoder => self.skip(1),
            Fixed8Decoder | Fixed8SignedDecoder | Fixed8Unsigned64Decoder => self.skip(8),
            Fixed64Decoder => self.skip(64),
            Qangle3Decoder(bits) => self.skip(3 * *bits as u32),
            UnsignedDecoder | BaseDecoder | CentityHandleDecoder | FloatSimulationTimeDecoder | SignedDecoder => {
                self.skip_varint();
            }
            QanglePresDecoder => {
                // 3 presence bits, then 20 bits per present component.
                let present = self.read_nbits(3)?;
                self.skip(present.count_ones() * 20);
            }
            Unsigned64Decoder => {
                self.read_varint_u_64()?;
            }
            QuantalizedFloatDecoder(idx) => match qf_map.map.get(&(*idx as u32)) {
                Some(qf) => qf.skip(self)?,
                None => return Err(DemoParserError::MalformedMessage),
            },
            StringDecoder => {
                while self.read_nbits(8)? != 0 {}
            }
            BinaryBlockDecoder => {
                let n = self.read_varint()?;
                self.skip(n.saturating_mul(8));
            }
            _ => {
                self.decode(decoder, qf_map)?;
            }
        }
        Ok(())
    }

    pub fn decode_binary_block(&mut self) -> Result<String, DemoParserError> {
        let n = self.read_varint()? as usize;
        let bytes = self.read_n_bytes(n)?;
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    /// Polymorphic pointer: whether it is set, then the index of the type it points to.
    pub fn decode_poly(&mut self) -> Result<(bool, u32), DemoParserError> {
        let is_set = self.read_boolean()?;
        let type_index = self.read_u_bit_var()?;
        Ok((is_set, type_index))
    }
    pub fn decode_qangle_variant_pres(&mut self) -> Result<[f32; 3], DemoParserError> {
        let mut v = [0.0; 3];

        let has_x = self.read_boolean()?;
        let has_y = self.read_boolean()?;
        let has_z = self.read_boolean()?;

        if has_x {
            v[0] = self.read_bit_coord_pres()?;
        }
        if has_y {
            v[1] = self.read_bit_coord_pres()?;
        }
        if has_z {
            v[2] = self.read_bit_coord_pres()?;
        }
        Ok(v)
    }

    pub fn read_bit_coord_pres(&mut self) -> Result<f32, DemoParserError> {
        return Ok(self.read_nbits(20)? as f32 * 360.0 / (1 << 20) as f32 - 180.0);
    }
    pub fn decode_qfloat(&mut self, qf_idx: u8, qf_map: &QfMapper) -> Result<Variant, DemoParserError> {
        match qf_map.map.get(&(qf_idx as u32)) {
            Some(qf) => Ok(Variant::F32(qf.decode(self)?)),
            None => Err(DemoParserError::MalformedMessage),
        }
    }
    pub fn decode_vector_float_coord(&mut self) -> Result<[f32; 3], DemoParserError> {
        let mut v = [0.0; 3];
        for idx in 0..3 {
            v[idx] = self.decode_float_coord()?;
        }
        Ok(v)
    }
    pub fn decode_ammo(&mut self) -> Result<u32, DemoParserError> {
        let ammo = self.read_varint()?;
        if ammo > 0 {
            return Ok(ammo - 1);
        }
        return Ok(ammo);
    }
    pub fn decode_vector_noscale(&mut self) -> Result<[f32; 3], DemoParserError> {
        let mut v = [0.0; 3];
        for idx in 0..3 {
            v[idx] = self.decode_noscale()?;
        }
        Ok(v)
    }
    pub fn decode_uint64(&mut self) -> Result<u64, DemoParserError> {
        let mut bytes = [0_u8; 8];
        self.read_n_bytes_mut(bytes.len(), &mut bytes)?;
        Ok(u64::from_ne_bytes(bytes))
    }
    pub fn decode_noscale(&mut self) -> Result<f32, DemoParserError> {
        Ok(f32::from_le_bytes(self.read_nbits(32)?.to_le_bytes()))
    }
    pub fn read_string(&mut self) -> Result<String, DemoParserError> {
        let mut s: Vec<u8> = vec![];
        loop {
            let c = self.read_nbits(8)? as u8;
            if c == 0 {
                break;
            }
            s.push(c);
        }
        Ok(String::from_utf8_lossy(&s).to_string())
    }
    pub fn decode_float_coord(&mut self) -> Result<f32, DemoParserError> {
        Ok(self.read_bit_coord())?
    }
    pub fn decode_simul_time(&mut self) -> Result<f32, DemoParserError> {
        Ok(self.read_varint()? as f32 * (1.0 / 30.0))
    }
    pub fn decode_normal(&mut self) -> Result<f32, DemoParserError> {
        let is_neg = self.read_boolean()?;
        let len = self.read_nbits(11)?;
        let result = (len as f64 * (1.0 / ((1 << 11) as f64) - 1.0)) as f32;
        match is_neg {
            true => Ok(-result),
            false => Ok(result),
        }
    }
    pub fn decode_normal_vec(&mut self) -> Result<[f32; 3], DemoParserError> {
        let mut v = [0.0; 3];
        let has_x = self.read_boolean()?;
        let has_y = self.read_boolean()?;
        if has_x {
            v[0] = self.decode_normal()?;
        }
        if has_y {
            v[1] = self.decode_normal()?;
        }
        let neg_z = self.read_boolean()?;
        let prod_sum = v[0] * v[0] + v[1] * v[1];
        if prod_sum < 1.0 {
            v[2] = (1.0 - prod_sum).sqrt() as f32;
        } else {
            v[2] = 0.0;
        }
        if neg_z {
            v[2] = -v[2];
        }
        Ok(v)
    }
    pub fn decode_qangle_pitch_yaw(&mut self) -> Result<[f32; 3], DemoParserError> {
        let mut v = [0.0; 3];
        v[0] = self.read_angle(32)?;
        v[1] = self.read_angle(32)?;
        v[2] = self.read_angle(32)?;
        Ok(v)
    }
    pub fn decode_qangle_all_3(&mut self, bits: u8) -> Result<[f32; 3], DemoParserError> {
        // Used by aimpunch props (not exposed atm) maybe wrong format? correct number of bits anyhow.
        let mut v = [0.0; 3];
        v[0] = f32::from_le_bytes(self.read_nbits(bits as u32)?.to_le_bytes());
        v[1] = f32::from_le_bytes(self.read_nbits(bits as u32)?.to_le_bytes());
        v[2] = f32::from_le_bytes(self.read_nbits(bits as u32)?.to_le_bytes());
        Ok(v)
    }
    pub fn decode_qangle_variant(&mut self) -> Result<[f32; 3], DemoParserError> {
        let mut v = [0.0; 3];
        let has_x = self.read_boolean()?;
        let has_y = self.read_boolean()?;
        let has_z = self.read_boolean()?;
        if has_x {
            v[0] = self.read_bit_coord()?;
        }
        if has_y {
            v[1] = self.read_bit_coord()?;
        }
        if has_z {
            v[2] = self.read_bit_coord()?;
        }
        Ok(v)
    }
    pub fn read_angle(&mut self, n: usize) -> Result<f32, DemoParserError> {
        return Ok(self.decode_noscale()? / ((1 << n) as f32));
    }
}

const QFF_ROUNDDOWN: u32 = 1 << 0;
const QFF_ROUNDUP: u32 = 1 << 1;
const QFF_ENCODE_ZERO: u32 = 1 << 2;
const QFF_ENCODE_INTEGERS: u32 = 1 << 3;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuantalizedFloat {
    low: f32,
    high: f32,
    high_low_mul: f32,
    dec_mul: f32,
    offset: f32,
    bit_count: u32,
    flags: u32,
    no_scale: bool,
}

impl QuantalizedFloat {
    // More or less directly translated from here:
    // https://github.com/dotabuff/manta/blob/09a1d60ef77f68eef84b79e9ca519caf76a1f291/quantizedfloat.go
    fn validate_flags(&mut self) {
        if self.flags == 0 {
            return;
        }
        if (self.low == 0.0 && (self.flags & QFF_ROUNDDOWN) != 0) || (self.high == 0.0 && (self.flags & QFF_ROUNDUP) != 0) {
            self.flags &= !QFF_ENCODE_ZERO;
        }
        if self.low == 0.0 && (self.flags & QFF_ENCODE_ZERO) != 0 {
            self.flags |= QFF_ROUNDDOWN;
            self.flags &= !QFF_ENCODE_ZERO;
        }
        if self.high == 0.0 && (self.flags & QFF_ENCODE_ZERO) != 0 {
            self.flags |= QFF_ROUNDUP;
            self.flags &= !QFF_ENCODE_ZERO;
        }
        if self.low > 0.0 || self.high < 0.0 {
            self.flags &= !QFF_ENCODE_ZERO;
        }
        if (self.flags & QFF_ENCODE_INTEGERS) != 0 {
            self.flags &= !(QFF_ROUNDUP | QFF_ROUNDDOWN | QFF_ENCODE_ZERO);
        }
    }
    fn assign_multipliers(&mut self, steps: u32) {
        self.high_low_mul = 0.0;
        let range = self.high - self.low;

        let high: u32;
        if self.bit_count == 32 {
            high = 0xFFFFFFFE;
        } else {
            high = (1 << self.bit_count) - 1;
        }

        let mut high_mul: f32;
        // Xd?
        if range.abs() <= 0.0 {
            high_mul = high as f32;
        } else {
            high_mul = (high as f32) / range;
        }

        if (high_mul * range > (high as f32)) || (((high_mul * range) as f64) > ((high as f32) as f64)) {
            let multipliers = vec![0.9999, 0.99, 0.9, 0.8, 0.7];
            for multiplier in multipliers {
                high_mul = (high as f32) / range * multiplier;
                if (high_mul * range > (high as f32)) || (((high_mul * range) as f64) > (high as f32) as f64) {
                    continue;
                }
                break;
            }
        }
        self.high_low_mul = high_mul;
        self.dec_mul = 1.0 / (steps - 1) as f32;
    }
    pub fn quantize(&mut self, val: f32) -> f32 {
        if val < self.low {
            return self.low;
        } else if val > self.high {
            return self.high;
        }
        // Round to nearest as the engine's encoder does: truncating can keep a
        // round-up/round-down/encode-zero flag the encoder dropped (bits=10,
        // low=0, high=102.3 with round-up, CBeam's m_fWidth: 1022.99994 must be
        // 1023), so a phantom flag bit is read and the entity stream desyncs.
        let i = ((val - self.low) * self.high_low_mul + 0.5) as u32;
        self.low + (self.high - self.low) * ((i as f32) * self.dec_mul)
    }
    /// Width in bits when no flag bits precede the value.
    #[inline(always)]
    pub fn fixed_bits(&self) -> Option<u32> {
        if self.flags & (QFF_ROUNDDOWN | QFF_ROUNDUP | QFF_ENCODE_ZERO) == 0 {
            Some(self.bit_count)
        } else {
            None
        }
    }
    /// Same bit consumption as `decode`, without computing the float.
    #[inline(always)]
    pub fn skip(&self, bitreader: &mut Bitreader) -> Result<(), DemoParserError> {
        if self.flags & QFF_ROUNDDOWN != 0 && bitreader.read_boolean()? {
            return Ok(());
        }
        if self.flags & QFF_ROUNDUP != 0 && bitreader.read_boolean()? {
            return Ok(());
        }
        if self.flags & QFF_ENCODE_ZERO != 0 && bitreader.read_boolean()? {
            return Ok(());
        }
        bitreader.skip(self.bit_count);
        Ok(())
    }
    pub fn decode(&self, bitreader: &mut Bitreader) -> Result<f32, DemoParserError> {
        if self.flags & QFF_ROUNDDOWN != 0 && bitreader.read_boolean()? {
            return Ok(self.low);
        }
        if self.flags & QFF_ROUNDUP != 0 && bitreader.read_boolean()? {
            return Ok(self.high);
        }
        if self.flags & QFF_ENCODE_ZERO != 0 && bitreader.read_boolean()? {
            return Ok(0.0);
        }
        let bits = bitreader.read_nbits(self.bit_count)?;
        Ok(self.low + (self.high - self.low) * bits as f32 * self.dec_mul)
    }
    pub fn new(bitcount: u32, flags: Option<i32>, low_value: Option<f32>, high_value: Option<f32>) -> Self {
        let mut qf = QuantalizedFloat {
            no_scale: false,
            bit_count: 0,
            dec_mul: 0.0,
            low: 0.0,
            high: 0.0,
            high_low_mul: 0.0,
            offset: 0.0,
            flags: 0,
        };

        if bitcount == 0 || bitcount >= 32 {
            qf.no_scale = true;
            qf.bit_count = 32;
            return qf;
        } else {
            qf.no_scale = false;
            qf.bit_count = bitcount;
            qf.offset = 0.0;

            if low_value.is_some() {
                qf.low = low_value.unwrap_or(0.0);
            } else {
                qf.low = 0.0;
            }
            if high_value.is_some() {
                qf.high = high_value.unwrap_or(0.0);
            } else {
                qf.high = 1.0;
            }
        }
        if flags.is_some() {
            qf.flags = flags.unwrap_or(0) as u32;
        } else {
            qf.flags = 0;
        }
        qf.validate_flags();
        let mut steps = 1 << qf.bit_count;

        if (qf.flags & QFF_ROUNDDOWN) != 0 {
            let range = qf.high - qf.low;
            qf.offset = range / (steps as f32);
            qf.high -= qf.offset;
        } else if (qf.flags & QFF_ROUNDUP) != 0 {
            let range = qf.high - qf.low;
            qf.offset = range / (steps as f32);
            qf.low += qf.offset;
        }
        if (qf.flags & QFF_ENCODE_INTEGERS) != 0 {
            let mut delta = qf.high - qf.low;
            if delta < 1.0 {
                delta = 1.0;
            }
            let delta_log2 = delta.log2().ceil();
            let range_2: u32 = 1 << delta_log2 as u32;
            let mut bit_count = qf.bit_count;
            loop {
                if (1 << bit_count) > range_2 {
                    break;
                } else {
                    bit_count += 1;
                }
            }
            if bit_count > qf.bit_count {
                qf.bit_count = bit_count;
                steps = 1 << qf.bit_count;
            }
            qf.offset = range_2 as f32 / steps as f32;
            qf.high = qf.low + ((range_2 as f32 - qf.offset) as f32);
        }

        qf.assign_multipliers(steps);

        if (qf.flags & QFF_ROUNDDOWN) != 0 {
            if qf.quantize(qf.low) == qf.low {
                qf.flags &= !QFF_ROUNDDOWN;
            }
        }
        if (qf.flags & QFF_ROUNDUP) != 0 {
            if qf.quantize(qf.high) == qf.high {
                qf.flags &= !QFF_ROUNDUP
            }
        }
        if (qf.flags & QFF_ENCODE_ZERO) != 0 {
            if qf.quantize(0.0) == 0.0 {
                qf.flags &= !QFF_ENCODE_ZERO;
            }
        }

        qf
    }
}

#[cfg(test)]
mod tests {
    use crate::second_pass::decoder::*;

    #[test]
    fn quantize_rounds_like_the_encoder() {
        // CBeam m_fWidth / m_fEndWidth: quantize(high) is 1022.99994 steps; truncated it kept the round-up flag
        let qf = QuantalizedFloat::new(10, Some(2), Some(0.0), Some(102.3));
        assert_eq!(qf.fixed_bits(), Some(10));
        // a range that was already exact keeps its flags as before
        let qf = QuantalizedFloat::new(10, Some(2), Some(-25.0), Some(25.0));
        assert_eq!(qf.fixed_bits(), Some(10));
    }

    #[test]
    fn fixed64_matches_byte_reader_at_all_alignments() {
        let bytes = [0x53, 0xc8, 0x91, 0xf2, 0x77, 0x04, 0xa5, 0x32, 0xe9, 0x88, 0x20, 0x3a];
        for len in 0..=bytes.len() {
            for offset in 0..8 {
                if len == 0 && offset != 0 {
                    continue;
                }
                let mut decoded = Bitreader::new(&bytes[..len]);
                let mut reference = Bitreader::new(&bytes[..len]);
                decoded.read_nbits(offset).unwrap();
                reference.read_nbits(offset).unwrap();
                let expected = reference.read_n_bytes(8)
                    .map(|bytes| u64::from_ne_bytes(bytes.try_into().unwrap()));
                assert_eq!(decoded.decode_uint64(), expected, "len={len}, offset={offset}");
                assert_eq!(decoded.bits_remaining(), reference.bits_remaining());
                if reference.bits_remaining().unwrap_or(0) > 0 {
                    assert_eq!(decoded.read_nbits(1), reference.read_nbits(1));
                }
            }
        }
    }

    #[test]
    fn fixed8_reads_one_raw_byte() {
        let qf_map = QfMapper {
            idx: 0,
            map: AHashMap::default(),
        };
        // 0x85 as a varint would also consume the next byte. fixed8 must not.
        let bytes = [0x85, 0x01, 0xff, 0x7f];
        let mut bitreader = Bitreader::new(&bytes);
        assert_eq!(bitreader.decode(&Fixed8Decoder, &qf_map), Ok(Variant::U32(0x85)));
        assert_eq!(bitreader.decode(&Fixed8Unsigned64Decoder, &qf_map), Ok(Variant::U64(1)));
        assert_eq!(bitreader.decode(&Fixed8SignedDecoder, &qf_map), Ok(Variant::I32(-1)));
        assert_eq!(bitreader.decode(&Fixed8SignedDecoder, &qf_map), Ok(Variant::I32(127)));
    }

    #[test]
    fn test_qfloat_new() {
        let qf = QuantalizedFloat::new(15, Some(1), None, Some(1024.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 1023.96875000000000000000000000000000,
            high_low_mul: 32.00000000000000000000000000000000,
            dec_mul: 0.00003051850944757461547851562500,
            offset: 0.03125000000000000000000000000000,
            bit_count: 15,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(15, Some(1), None, Some(1024.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 1023.96875000000000000000000000000000,
            high_low_mul: 32.00000000000000000000000000000000,
            dec_mul: 0.00003051850944757461547851562500,
            offset: 0.03125000000000000000000000000000,
            bit_count: 15,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(15, Some(1), None, Some(1024.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 1023.96875000000000000000000000000000,
            high_low_mul: 32.00000000000000000000000000000000,
            dec_mul: 0.00003051850944757461547851562500,
            offset: 0.03125000000000000000000000000000,
            bit_count: 15,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, Some(5), Some(-4.000000), Some(12.000000));
        let correct = QuantalizedFloat {
            low: -4.00000000000000000000000000000000,
            high: 11.93750000000000000000000000000000,
            high_low_mul: 16.00000000000000000000000000000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.06250000000000000000000000000000,
            bit_count: 8,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, None, None, Some(1.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 1.00000000000000000000000000000000,
            high_low_mul: 255.00000000000000000000000000000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.00000000000000000000000000000000,
            bit_count: 8,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(15, Some(-8), None, Some(1.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 0.99996948242187500000000000000000,
            high_low_mul: 32768.00000000000000000000000000000000,
            dec_mul: 0.00003051850944757461547851562500,
            offset: 0.00003051757812500000000000000000,
            bit_count: 15,
            flags: 4294967288,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(15, Some(-8), None, Some(1.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 0.99996948242187500000000000000000,
            high_low_mul: 32768.00000000000000000000000000000000,
            dec_mul: 0.00003051850944757461547851562500,
            offset: 0.00003051757812500000000000000000,
            bit_count: 15,
            flags: 4294967288,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(10, Some(1), None, Some(1024.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 1023.00000000000000000000000000000000,
            high_low_mul: 1.00000000000000000000000000000000,
            dec_mul: 0.00097751710563898086547851562500,
            offset: 1.00000000000000000000000000000000,
            bit_count: 10,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(10, Some(1), None, Some(256.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 255.75000000000000000000000000000000,
            high_low_mul: 4.00000000000000000000000000000000,
            dec_mul: 0.00097751710563898086547851562500,
            offset: 0.25000000000000000000000000000000,
            bit_count: 10,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(18, Some(4), Some(-4096.000000), Some(4096.000000));
        let correct = QuantalizedFloat {
            low: -4096.00000000000000000000000000000000,
            high: 4096.00000000000000000000000000000000,
            high_low_mul: 31.99987792968750000000000000000000,
            dec_mul: 0.00000381471181754022836685180664,
            offset: 0.00000000000000000000000000000000,
            bit_count: 18,
            flags: 4,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(18, Some(4), Some(-4096.000000), Some(4096.000000));
        let correct = QuantalizedFloat {
            low: -4096.00000000000000000000000000000000,
            high: 4096.00000000000000000000000000000000,
            high_low_mul: 31.99987792968750000000000000000000,
            dec_mul: 0.00000381471181754022836685180664,
            offset: 0.00000000000000000000000000000000,
            bit_count: 18,
            flags: 4,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(18, Some(4), Some(-4096.000000), Some(4096.000000));
        let correct = QuantalizedFloat {
            low: -4096.00000000000000000000000000000000,
            high: 4096.00000000000000000000000000000000,
            high_low_mul: 31.99987792968750000000000000000000,
            dec_mul: 0.00000381471181754022836685180664,
            offset: 0.00000000000000000000000000000000,
            bit_count: 18,
            flags: 4,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(15, Some(1), None, Some(1024.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 1023.96875000000000000000000000000000,
            high_low_mul: 32.00000000000000000000000000000000,
            dec_mul: 0.00003051850944757461547851562500,
            offset: 0.03125000000000000000000000000000,
            bit_count: 15,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(15, Some(1), None, Some(1024.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 1023.96875000000000000000000000000000,
            high_low_mul: 32.00000000000000000000000000000000,
            dec_mul: 0.00003051850944757461547851562500,
            offset: 0.03125000000000000000000000000000,
            bit_count: 15,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(15, Some(1), None, Some(1024.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 1023.96875000000000000000000000000000,
            high_low_mul: 32.00000000000000000000000000000000,
            dec_mul: 0.00003051850944757461547851562500,
            offset: 0.03125000000000000000000000000000,
            bit_count: 15,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, Some(1), None, Some(4.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 3.98437500000000000000000000000000,
            high_low_mul: 64.00000000000000000000000000000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.01562500000000000000000000000000,
            bit_count: 8,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(32, None, None, None);
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 0.00000000000000000000000000000000,
            high_low_mul: 0.00000000000000000000000000000000,
            dec_mul: 0.00000000000000000000000000000000,
            offset: 0.00000000000000000000000000000000,
            bit_count: 32,
            flags: 0,
            no_scale: true,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(32, None, None, None);
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 0.00000000000000000000000000000000,
            high_low_mul: 0.00000000000000000000000000000000,
            dec_mul: 0.00000000000000000000000000000000,
            offset: 0.00000000000000000000000000000000,
            bit_count: 32,
            flags: 0,
            no_scale: true,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(32, None, None, None);
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 0.00000000000000000000000000000000,
            high_low_mul: 0.00000000000000000000000000000000,
            dec_mul: 0.00000000000000000000000000000000,
            offset: 0.00000000000000000000000000000000,
            bit_count: 32,
            flags: 0,
            no_scale: true,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(10, Some(4), Some(-64.000000), Some(64.000000));
        let correct = QuantalizedFloat {
            low: -64.00000000000000000000000000000000,
            high: 64.00000000000000000000000000000000,
            high_low_mul: 7.99218750000000000000000000000000,
            dec_mul: 0.00097751710563898086547851562500,
            offset: 0.00000000000000000000000000000000,
            bit_count: 10,
            flags: 4,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(10, Some(4), Some(-64.000000), Some(64.000000));
        let correct = QuantalizedFloat {
            low: -64.00000000000000000000000000000000,
            high: 64.00000000000000000000000000000000,
            high_low_mul: 7.99218750000000000000000000000000,
            dec_mul: 0.00097751710563898086547851562500,
            offset: 0.00000000000000000000000000000000,
            bit_count: 10,
            flags: 4,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(20, Some(4), None, Some(128.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 127.99987792968750000000000000000000,
            high_low_mul: 8192.00000000000000000000000000000000,
            dec_mul: 0.00000095367522590095177292823792,
            offset: 0.00012207031250000000000000000000,
            bit_count: 20,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, Some(-8), None, Some(1.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 0.99609375000000000000000000000000,
            high_low_mul: 256.00000000000000000000000000000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.00390625000000000000000000000000,
            bit_count: 8,
            flags: 4294967288,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(20, Some(1), None, Some(256.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 255.99975585937500000000000000000000,
            high_low_mul: 4096.00000000000000000000000000000000,
            dec_mul: 0.00000095367522590095177292823792,
            offset: 0.00024414062500000000000000000000,
            bit_count: 20,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(10, Some(2), Some(-25.000000), Some(25.000000));
        let correct = QuantalizedFloat {
            low: -24.95117187500000000000000000000000,
            high: 25.00000000000000000000000000000000,
            high_low_mul: 20.47999954223632812500000000000000,
            dec_mul: 0.00097751710563898086547851562500,
            offset: 0.04882812500000000000000000000000,
            bit_count: 10,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(10, Some(2), None, Some(102.300003));
        let correct = QuantalizedFloat {
            low: 0.09990234673023223876953125000000,
            high: 102.30000305175781250000000000000000,
            high_low_mul: 10.00977420806884765625000000000000,
            dec_mul: 0.00097751710563898086547851562500,
            offset: 0.09990234673023223876953125000000,
            bit_count: 10,
            flags: 0, // quantize(high) == high once rounded to nearest: the round-up flag is dropped, as the engine's encoder does
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(10, Some(2), None, Some(102.300003));
        let correct = QuantalizedFloat {
            low: 0.09990234673023223876953125000000,
            high: 102.30000305175781250000000000000000,
            high_low_mul: 10.00977420806884765625000000000000,
            dec_mul: 0.00097751710563898086547851562500,
            offset: 0.09990234673023223876953125000000,
            bit_count: 10,
            flags: 0, // quantize(high) == high once rounded to nearest: the round-up flag is dropped, as the engine's encoder does
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, Some(1), None, Some(64.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 63.75000000000000000000000000000000,
            high_low_mul: 4.00000000000000000000000000000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.25000000000000000000000000000000,
            bit_count: 8,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, Some(1), None, Some(256.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 255.00000000000000000000000000000000,
            high_low_mul: 1.00000000000000000000000000000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 1.00000000000000000000000000000000,
            bit_count: 8,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, None, None, Some(100.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 100.00000000000000000000000000000000,
            high_low_mul: 2.54999995231628417968750000000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.00000000000000000000000000000000,
            bit_count: 8,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(12, Some(1), None, Some(2048.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 2047.50000000000000000000000000000000,
            high_low_mul: 2.00000000000000000000000000000000,
            dec_mul: 0.00024420025874860584735870361328,
            offset: 0.50000000000000000000000000000000,
            bit_count: 12,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(17, Some(4), Some(-4096.000000), Some(4096.000000));
        let correct = QuantalizedFloat {
            low: -4096.00000000000000000000000000000000,
            high: 4096.00000000000000000000000000000000,
            high_low_mul: 15.99987792968750000000000000000000,
            dec_mul: 0.00000762945273891091346740722656,
            offset: 0.00000000000000000000000000000000,
            bit_count: 17,
            flags: 4,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, None, None, Some(360.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 360.00000000000000000000000000000000,
            high_low_mul: 0.70833331346511840820312500000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.00000000000000000000000000000000,
            bit_count: 8,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, None, None, Some(360.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 360.00000000000000000000000000000000,
            high_low_mul: 0.70833331346511840820312500000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.00000000000000000000000000000000,
            bit_count: 8,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(16, Some(1), None, Some(500.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 499.99237060546875000000000000000000,
            high_low_mul: 131.05889892578125000000000000000000,
            dec_mul: 0.00001525902189314365386962890625,
            offset: 0.00762939453125000000000000000000,
            bit_count: 16,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(18, Some(1), None, Some(1500.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 1499.99426269531250000000000000000000,
            high_low_mul: 174.76266479492187500000000000000000,
            dec_mul: 0.00000381471181754022836685180664,
            offset: 0.00572204589843750000000000000000,
            bit_count: 18,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(11, None, Some(-1.000000), Some(63.000000));
        let correct = QuantalizedFloat {
            low: -1.00000000000000000000000000000000,
            high: 63.00000000000000000000000000000000,
            high_low_mul: 31.98437500000000000000000000000000,
            dec_mul: 0.00048851978499442338943481445312,
            offset: 0.00000000000000000000000000000000,
            bit_count: 11,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(7, Some(1), None, Some(360.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 357.18750000000000000000000000000000,
            high_low_mul: 0.35555556416511535644531250000000,
            dec_mul: 0.00787401571869850158691406250000,
            offset: 2.81250000000000000000000000000000,
            bit_count: 7,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(6, Some(2), None, Some(64.000000));
        let correct = QuantalizedFloat {
            low: 1.00000000000000000000000000000000,
            high: 64.00000000000000000000000000000000,
            high_low_mul: 1.00000000000000000000000000000000,
            dec_mul: 0.01587301678955554962158203125000,
            offset: 1.00000000000000000000000000000000,
            bit_count: 6,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, Some(1), None, Some(1.000000));
        let correct = QuantalizedFloat {
            low: 0.00000000000000000000000000000000,
            high: 0.99609375000000000000000000000000,
            high_low_mul: 256.00000000000000000000000000000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.00390625000000000000000000000000,
            bit_count: 8,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(10, None, Some(0.100000), Some(10.000000));
        let correct = QuantalizedFloat {
            low: 0.10000000149011611938476562500000,
            high: 10.00000000000000000000000000000000,
            high_low_mul: 103.33333587646484375000000000000000,
            dec_mul: 0.00097751710563898086547851562500,
            offset: 0.00000000000000000000000000000000,
            bit_count: 10,
            flags: 0,
            no_scale: false,
        };
        assert_eq!(qf, correct);
        let qf = QuantalizedFloat::new(8, Some(2), None, Some(60.000000));
        let correct = QuantalizedFloat {
            low: 0.23437500000000000000000000000000,
            high: 60.00000000000000000000000000000000,
            high_low_mul: 4.26624011993408203125000000000000,
            dec_mul: 0.00392156885936856269836425781250,
            offset: 0.23437500000000000000000000000000,
            bit_count: 8,
            flags: 0, // quantize(high) == high once rounded to nearest: the round-up flag is dropped, as the engine's encoder does
            no_scale: false,
        };
        assert_eq!(qf, correct);
    }
}

impl fmt::Display for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:?}", self)
    }
}
