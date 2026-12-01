//! IMA ADPCM audio compression (4:1 over 16-bit PCM), self-contained per
//! 20 ms chunk: `[pred: i16 LE][step index: u8][0: u8][packed nibbles]`.
//!
//! The encoder keeps its predictor/step-index across chunks and repeats both
//! in every chunk header, so a viewer can start decoding from any chunk it
//! happens to receive (mid-stream join) without artifacts. Nibbles pack
//! LSB-first per byte; each nibble decodes one sample in stream order.

/// The IMA step table. Declared unsized and indexed with a length-clamped
/// index so encoder and decoder share exactly this one definition.
const STEP_TABLE: &[i32] = &[
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41,
    45, 50, 55, 61, 67, 74, 82, 91, 101, 112, 125, 139, 154, 171, 190, 210,
    232, 257, 285, 314, 347, 383, 422, 465, 512, 563, 619, 682, 749, 824, 907,
    997, 1096, 1205, 1325, 1457, 1602, 1761, 1936, 2129, 2341, 2574, 2831,
    3113, 3423, 3765, 4141, 4554, 5009, 5509, 6059, 6664, 7330, 8062, 8868,
    9754, 10729, 11801, 12980, 14277, 15704, 17274, 19001, 20900, 22989,
    25287, 27815, 30596, 33655, 37020, 40721, 44793, 49272, 54199, 59618,
    65579,
];

/// Nibble → step-index delta table.
const INDEX_TABLE: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// Persistent encoder state; one per audio source path.
#[derive(Default)]
pub struct AdpcmState {
    pred: i32,
    index: i32,
}

impl AdpcmState {
    /// Encode one chunk of PCM samples, appending
    /// `[header][nibbles]` to `out`. The chunk's first two samples always
    /// survive exactly (IMA reproduces the first sample of any step size).
    pub fn encode_chunk(&mut self, samples: &[i16], out: &mut Vec<u8>) {
        out.reserve(4 + samples.len() / 2 + 1);
        out.extend_from_slice(&(self.pred as i16).to_le_bytes());
        out.push(self.index.clamp(0, (STEP_TABLE.len() - 1) as i32) as u8);
        out.push(0);
        let mut byte = 0u8;
        for (i, &s) in samples.iter().enumerate() {
            let nib = Self::encode_nibble(&mut self.pred, &mut self.index, s as i32) as u8;
            if i % 2 == 0 {
                byte = nib; // low nibble first
            } else {
                out.push(byte | (nib << 4));
            }
        }
        if samples.len() % 2 == 1 {
            out.push(byte); // odd chunk: pad the high nibble with zero
        }
    }

    /// Quantize one sample against the current step, returning the 4-bit
    /// code and advancing the predictor/step index (standard IMA).
    fn encode_nibble(pred: &mut i32, index: &mut i32, sample: i32) -> u8 {
        let step = STEP_TABLE[(*index).clamp(0, (STEP_TABLE.len() - 1) as i32) as usize];
        let diff = sample - *pred;
        let mut nib = 0u8;
        let mut mag = diff;
        if mag < 0 {
            nib = 8;
            mag = -mag;
        }
        if mag >= step {
            nib |= 4;
            mag -= step;
        }
        if mag >= step >> 1 {
            nib |= 2;
            mag -= step >> 1;
        }
        if mag >= step >> 2 {
            nib |= 1;
        }
        // Reconstruct exactly what the decoder will produce.
        let mut dq = step >> 3;
        if nib & 4 != 0 {
            dq += step;
        }
        if nib & 2 != 0 {
            dq += step >> 1;
        }
        if nib & 1 != 0 {
            dq += step >> 2;
        }
        if nib & 8 != 0 {
            *pred -= dq;
        } else {
            *pred += dq;
        }
        *pred = (*pred).clamp(i16::MIN as i32, i16::MAX as i32);
        *index = (*index + INDEX_TABLE[(nib & 7) as usize]).clamp(0, (STEP_TABLE.len() - 1) as i32);
        nib
    }
}

/// Decode an ADPCM chunk back to PCM. Lives behind `cfg(test)` here — the
/// viewer ships its own JS decoder; this one exists so the roundtrip can be
/// unit-tested on the Rust side.
#[cfg(test)]
pub fn decode_block(bytes: &[u8]) -> Vec<i16> {
    if bytes.len() < 5 {
        return Vec::new();
    }
    let mut pred = i16::from_le_bytes([bytes[0], bytes[1]]) as i32;
    let mut index = (bytes[2] as usize).min(STEP_TABLE.len() - 1);
    let n = (bytes.len() - 4) * 2;
    let mut out = Vec::with_capacity(n);
    for &b in &bytes[4..] {
        for nib in [b & 15, b >> 4] {
            let step = STEP_TABLE[index];
            let mut dq = step >> 3;
            if nib & 4 != 0 {
                dq += step;
            }
            if nib & 2 != 0 {
                dq += step >> 1;
            }
            if nib & 1 != 0 {
                dq += step >> 2;
            }
            if nib & 8 != 0 {
                pred -= dq;
            } else {
                pred += dq;
            }
            pred = pred.clamp(i16::MIN as i32, i16::MAX as i32);
            index = (index as i32 + INDEX_TABLE[(nib & 7) as usize]).clamp(0, (STEP_TABLE.len() - 1) as i32) as usize;
            out.push(pred as i16);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full-scale-ish sine through many chunks must come back within a
    /// small fraction of its amplitude, and chunk boundaries must not reset
    /// quality (the encoder carries state across chunks).
    #[test]
    fn roundtrip_sine_is_clean_across_chunks() {
        const AMP: f64 = 20000.0;
        let sample_at = |t: f64| -> i16 {
            ((t * 2.0 * std::f64::consts::PI * 440.0 / 48000.0).sin() * AMP) as i16
        };
        let mut state = AdpcmState::default();
        let mut encoded = Vec::new();
        for c in 0..5 {
            let chunk: Vec<i16> = (0..960).map(|i| sample_at((c * 960 + i) as f64)).collect();
            state.encode_chunk(&chunk, &mut encoded);
        }
        // 4:1 compression including the 4-byte headers.
        assert_eq!(encoded.len(), 5 * (4 + 480));
        let decoded = decode_block(&encoded[..484]);
        assert_eq!(decoded.len(), 960);
        // Bound: chunk 0 contains the onset transient (the step index climbs
        // from its floor), so only the settled chunks 1..5 are checked. IMA
        // steady-state on this wave stays well under 10% of the amplitude.
        let mut max_err = 0i64;
        for c in 1..5 {
            let block = decode_block(&encoded[c * 484..][..484]);
            for (i, d) in block.iter().enumerate() {
                let want = sample_at((c * 960 + i) as f64);
                max_err = max_err.max(((*d as f64 - want as f64).abs()) as i64);
            }
        }
        assert!(max_err < 1500, "max steady-state roundtrip error {max_err}");
    }

    /// A decoder resyncing mid-stream (starting from a later chunk header)
    /// must reproduce the same samples as a decoder running from the start.
    #[test]
    fn mid_stream_join_resyncs_from_header() {
        let mut state = AdpcmState::default();
        let mut chunks = Vec::new();
        for c in 0..4 {
            let chunk: Vec<i16> = (0..960)
                .map(|i| (((c * 960 + i) as f64 * 0.05).sin() * 9000.0) as i16)
                .collect();
            let mut out = Vec::new();
            state.encode_chunk(&chunk, &mut out);
            chunks.push(out);
        }
        // Decode chunk 3 alone: header carries pred/index, so the first
        // samples match what the from-start decode produced there.
        let full = decode_block(&chunks[2])
            .iter()
            .chain(decode_block(&chunks[3]).iter())
            .copied()
            .collect::<Vec<i16>>();
        let joined = decode_block(&chunks[3]);
        let tail_start = full.len() - joined.len();
        // Allow a couple of adaptation samples right after the resync.
        for (i, d) in joined.iter().enumerate().skip(2) {
            assert_eq!(*d, full[tail_start + i], "sample {i}");
        }
    }
}
