//! Canonical Intel/DVI 4-bit IMA-ADPCM codec matching `ios-bridge/OrbBridge/ImaAdpcm.swift` bit-for-bit.
//!
//! Block wire format:
//! `[i16 sample0 LE (2B)][u8 step_index (1B)][u8 flags (1B)][packed nibbles...]`
//! - `flags & 0x01 == 1` indicates `(sample_count - 1)` is odd (high nibble of final byte is padding).

pub const MAX_ADPCM_BLOCK_SAMPLES: usize = 1800;

const INDEX_TABLE: [i8; 16] = [
    -1, -1, -1, -1, 2, 4, 6, 8,
    -1, -1, -1, -1, 2, 4, 6, 8,
];

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17,
    19, 21, 23, 25, 28, 31, 34, 37, 41, 45,
    50, 55, 60, 66, 73, 80, 88, 97, 107, 118,
    130, 143, 157, 173, 190, 209, 230, 253, 279, 307,
    337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
    876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358,
    5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899,
    15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Debug, Default)]
pub struct ImaAdpcmEncoder {
    step_index: usize,
}

impl ImaAdpcmEncoder {
    pub fn new() -> Self {
        Self { step_index: 0 }
    }

    /// Encodes `pcm_s16le` (even number of bytes) into a self-contained ADPCM block.
    pub fn encode_block(&mut self, pcm_s16le: &[u8]) -> Vec<u8> {
        let sample_count = pcm_s16le.len() / 2;
        if sample_count == 0 {
            return Vec::new();
        }

        let read_sample = |i: usize| -> i16 {
            i16::from_le_bytes([pcm_s16le[i * 2], pcm_s16le[i * 2 + 1]])
        };

        let s0 = read_sample(0);
        let mut predictor = s0 as i32;
        let header_step_index = self.step_index.min(88) as u8;
        let nibble_count = sample_count - 1;
        let flags: u8 = if (nibble_count & 1) == 1 { 0x01 } else { 0x00 };

        let mut out = Vec::with_capacity(4 + (nibble_count + 1) / 2);
        out.extend_from_slice(&s0.to_le_bytes());
        out.push(header_step_index);
        out.push(flags);

        let mut packed_byte: u8 = 0;
        let mut have_low = false;

        for i in 1..sample_count {
            let sample = read_sample(i) as i32;
            let step = STEP_TABLE[self.step_index];
            let mut diff = sample - predictor;
            let mut code: u8 = 0;
            if diff < 0 {
                code = 8;
                diff = -diff;
            }
            let mut vpdiff = step >> 3;
            if diff >= step {
                code |= 4;
                diff -= step;
                vpdiff += step;
            }
            let step2 = step >> 1;
            if diff >= step2 {
                code |= 2;
                diff -= step2;
                vpdiff += step2;
            }
            let step4 = step >> 2;
            if diff >= step4 {
                code |= 1;
                vpdiff += step4;
            }

            if (code & 8) != 0 {
                predictor -= vpdiff;
            } else {
                predictor += vpdiff;
            }
            predictor = predictor.clamp(-32768, 32767);
            self.step_index =
                (self.step_index as i32 + INDEX_TABLE[code as usize] as i32).clamp(0, 88) as usize;

            if !have_low {
                packed_byte = code & 0x0F;
                have_low = true;
            } else {
                packed_byte |= (code & 0x0F) << 4;
                out.push(packed_byte);
                packed_byte = 0;
                have_low = false;
            }
        }

        if have_low {
            out.push(packed_byte);
        }
        out
    }
}

pub struct ImaAdpcmDecoder;

impl ImaAdpcmDecoder {
    /// Decodes a self-contained ADPCM block back into S16_LE PCM bytes.
    pub fn decode_block(block: &[u8]) -> Vec<u8> {
        if block.len() < 4 {
            return Vec::new();
        }
        let s0 = i16::from_le_bytes([block[0], block[1]]);
        let mut predictor = s0 as i32;
        let mut step_index = (block[2] as usize).min(88);
        let odd_last = (block[3] & 0x01) != 0;
        let payload_bytes = block.len() - 4;
        let nibble_count = payload_bytes * 2 - usize::from(odd_last && payload_bytes > 0);

        let mut out = Vec::with_capacity((1 + nibble_count) * 2);
        out.push(block[0]);
        out.push(block[1]);

        for n in 0..nibble_count {
            let byte_val = block[4 + (n / 2)];
            let code = usize::from(if (n & 1) == 0 {
                byte_val & 0x0F
            } else {
                (byte_val >> 4) & 0x0F
            });
            let step = STEP_TABLE[step_index];
            let mut vpdiff = step >> 3;
            if (code & 4) != 0 {
                vpdiff += step;
            }
            if (code & 2) != 0 {
                vpdiff += step >> 1;
            }
            if (code & 1) != 0 {
                vpdiff += step >> 2;
            }
            if (code & 8) != 0 {
                predictor -= vpdiff;
            } else {
                predictor += vpdiff;
            }
            predictor = predictor.clamp(-32768, 32767);
            step_index =
                (step_index as i32 + INDEX_TABLE[code] as i32).clamp(0, 88) as usize;

            out.extend_from_slice(&(predictor as i16).to_le_bytes());
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples_to_le(samples: &[i16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    fn le_to_samples(bytes: &[u8]) -> Vec<i16> {
        bytes
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect()
    }

    #[test]
    fn golden_vector_matches_swift_codec_bit_for_bit() {
        let samples = [0i16, 1000, 4000, 12000, 16000, 8000, -4000, -12000];
        let pcm = samples_to_le(&samples);
        let mut enc = ImaAdpcmEncoder::new();
        let encoded = enc.encode_block(&pcm);
        assert_eq!(encoded, vec![0x00, 0x00, 0x00, 0x01, 0x77, 0x77, 0xF7, 0x0F]);

        let decoded = ImaAdpcmDecoder::decode_block(&encoded);
        assert_eq!(decoded.len(), samples.len() * 2);
    }

    #[test]
    fn sine_wave_round_trip_even_odd_and_multi_block_snr() {
        for count in [1599usize, 1600, 3600] {
            let orig: Vec<i16> = (0..count)
                .map(|i| ((i as f64 * 0.15).sin() * 16_000.0) as i16)
                .collect();
            let pcm = samples_to_le(&orig);
            let mut enc = ImaAdpcmEncoder::new();
            let mut decoded = Vec::new();
            for chunk in pcm.chunks(MAX_ADPCM_BLOCK_SAMPLES * 2) {
                let block = enc.encode_block(chunk);
                decoded.extend_from_slice(&ImaAdpcmDecoder::decode_block(&block));
            }
            let rec = le_to_samples(&decoded);
            assert_eq!(rec.len(), orig.len());

            let mut sig_pow = 0.0f64;
            let mut err_pow = 0.0f64;
            for (&a, &b) in orig.iter().zip(rec.iter()) {
                let sa = a as f64;
                let diff = sa - b as f64;
                sig_pow += sa * sa;
                err_pow += diff * diff;
            }
            let snr_db = 10.0 * (sig_pow / err_pow.max(1.0)).log10();
            assert!(snr_db > 24.0, "count={count} snr_db={snr_db:.2}");
        }
    }
}
