use std::cmp::Ordering;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub struct VectorHit {
    pub id: String,
    pub cosine: f64,
}

#[must_use]
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x007f_ffff;

    if exp == 0xff {
        if frac == 0 {
            return sign | 0x7c00;
        }
        let payload = ((frac >> 13) as u16).max(1);
        return sign | 0x7c00 | payload;
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7c00;
    }
    if unbiased < -24 {
        return sign;
    }
    if unbiased < -14 {
        let shift = (-14 - unbiased) as u32;
        let mant = 0x0080_0000 | frac;
        let round_shift = shift + 13;
        let half = 1u32 << (round_shift - 1);
        let mask = (1u32 << round_shift) - 1;
        let mut sub = mant >> round_shift;
        let rem = mant & mask;
        if rem > half || (rem == half && (sub & 1) == 1) {
            sub += 1;
        }
        return sign | (sub as u16);
    }

    let h_exp = (unbiased + 15) as u16;
    let mut h_frac = (frac >> 13) as u16;
    let rem = frac & 0x1fff;
    if rem > 0x1000 || (rem == 0x1000 && (h_frac & 1) == 1) {
        h_frac += 1;
        if h_frac == 0x0400 {
            let next_exp = h_exp + 1;
            if next_exp >= 31 {
                return sign | 0x7c00;
            }
            return sign | (next_exp << 10);
        }
    }
    sign | (h_exp << 10) | h_frac
}

#[must_use]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1f);
    let frac = u32::from(bits & 0x03ff);

    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(sign);
        }
        let mut mant = frac;
        let mut shift = 0u32;
        while (mant & 0x0400) == 0 {
            mant <<= 1;
            shift += 1;
        }
        let f_exp = (127 - 14 - shift) << 23;
        let f_frac = (mant & 0x03ff) << 13;
        return f32::from_bits(sign | f_exp | f_frac);
    }
    if exp == 31 {
        let f_frac = frac << 13;
        return f32::from_bits(sign | 0x7f80_0000 | f_frac);
    }
    let f_exp = (exp + (127 - 15)) << 23;
    let f_frac = frac << 13;
    f32::from_bits(sign | f_exp | f_frac)
}

#[must_use]
pub fn l2_normalize(values: &[f32]) -> Option<Vec<f32>> {
    if values.is_empty() {
        return None;
    }
    let mut sum = 0.0f64;
    for &v in values {
        if !v.is_finite() {
            return None;
        }
        let d = f64::from(v);
        sum += d * d;
    }
    let norm = sum.sqrt();
    if !norm.is_finite() || norm <= 1e-12 {
        return None;
    }
    let inv = 1.0 / norm;
    let mut out = Vec::with_capacity(values.len());
    for &v in values {
        out.push((f64::from(v) * inv) as f32);
    }
    Some(out)
}

#[must_use]
pub fn encode_f16_le(values: &[f32]) -> Option<Vec<u8>> {
    let unit = l2_normalize(values)?;
    let mut out = Vec::with_capacity(unit.len() * 2);
    for v in unit {
        out.extend_from_slice(&f32_to_f16(v).to_le_bytes());
    }
    Some(out)
}

#[must_use]
pub fn decode_f16_le(bytes: &[u8], dims: usize) -> Option<Vec<u16>> {
    if dims == 0 || bytes.len() != dims.checked_mul(2)? {
        return None;
    }
    let mut out = Vec::with_capacity(dims);
    for chunk in bytes.as_chunks::<2>().0 {
        out.push(u16::from_le_bytes(*chunk));
    }
    Some(out)
}

#[must_use]
pub fn decode_unit_f16_le(bytes: &[u8], dims: usize) -> Option<Vec<f32>> {
    let halves = decode_f16_le(bytes, dims)?;
    Some(halves.into_iter().map(f16_to_f32).collect())
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| f64::from(*x) * f64::from(*y))
        .sum()
}

#[derive(Clone, Debug, Default)]
pub struct Vectors {
    at: HashMap<String, Vec<f32>>,
}

impl Vectors {
    #[must_use]
    pub fn new(rows: Vec<(String, Vec<f32>)>) -> Self {
        Self {
            at: rows.into_iter().collect(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }

    #[must_use]
    pub fn cosine(&self, a: &str, b: &str) -> Option<f64> {
        let (x, y) = (self.at.get(a)?, self.at.get(b)?);
        (x.len() == y.len()).then(|| dot(x, y))
    }

    #[must_use]
    pub fn nearest_among(
        &self,
        id: &str,
        candidates: &[&str],
        limit: usize,
        min_cosine: f64,
    ) -> Vec<VectorHit> {
        let mut hits: Vec<VectorHit> = candidates
            .iter()
            .filter(|c| **c != id)
            .filter_map(|c| {
                let cosine = self.cosine(id, c)?;
                (cosine.is_finite() && cosine >= min_cosine).then(|| VectorHit {
                    id: (*c).to_owned(),
                    cosine,
                })
            })
            .collect();
        hits.sort_by(|a, b| {
            b.cosine
                .partial_cmp(&a.cosine)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.id.cmp(&b.id))
        });
        hits.truncate(limit);
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_round_trip_preserves_unit_vectors_and_specials() {
        let samples = [
            0.0f32, -0.0, 1.0, -1.0, 0.5, -0.25, 0.0001, 0.123456, 3.5, 65504.0,
        ];
        for sample in samples {
            let encoded = f32_to_f16(sample);
            let decoded = f16_to_f32(encoded);
            let tol = (sample.abs() * 0.002).max(1e-4);
            assert!(
                (decoded - sample).abs() <= tol,
                "sample {sample} decoded as {decoded}"
            );
        }
        assert!(f16_to_f32(f32_to_f16(f32::INFINITY)).is_infinite());
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
    }

    #[test]
    fn vectors_rank_neighbors_above_the_floor() {
        let unit = |v: &[f32]| {
            let bytes = encode_f16_le(v).unwrap_or_default();
            decode_unit_f16_le(&bytes, v.len()).unwrap_or_default()
        };
        let vs = Vectors::new(vec![
            ("a".to_owned(), unit(&[1.0, 0.0, 0.0])),
            ("b".to_owned(), unit(&[0.9, 0.4, 0.0])),
            ("c".to_owned(), unit(&[0.0, 1.0, 0.0])),
        ]);
        let hits = vs.nearest_among("a", &["a", "b", "c"], 5, 0.5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "b");
        assert!(vs.cosine("a", "c").is_some_and(|c| c.abs() < 0.01));
        assert!(vs.cosine("a", "missing").is_none());
    }
}
