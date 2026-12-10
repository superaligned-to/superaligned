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

fn dot_f16_f32(row: &[u16], query: &[f32]) -> f64 {
    let mut acc = 0.0f64;
    for (&h, &q) in row.iter().zip(query.iter()) {
        acc += f64::from(f16_to_f32(h)) * f64::from(q);
    }
    acc
}

#[derive(Clone, Debug, Default)]
pub struct VectorIndex {
    model_id: String,
    dims: usize,
    ids: Vec<String>,
    live: Vec<bool>,
    data: Vec<u16>,
    at: HashMap<String, usize>,
    alive: usize,
}

impl VectorIndex {
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn new(model_id: impl Into<String>, dims: usize) -> Self {
        Self {
            model_id: model_id.into(),
            dims,
            ids: Vec::new(),
            live: Vec::new(),
            data: Vec::new(),
            at: HashMap::new(),
            alive: 0,
        }
    }

    #[must_use]
    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    #[must_use]
    pub fn dims(&self) -> usize {
        self.dims
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.alive
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.alive == 0
    }

    pub fn clear(&mut self) {
        self.ids.clear();
        self.live.clear();
        self.data.clear();
        self.at.clear();
        self.alive = 0;
        self.dims = 0;
    }

    pub fn reset_model(&mut self, model_id: impl Into<String>, dims: usize) {
        self.clear();
        self.model_id = model_id.into();
        self.dims = dims;
    }

    pub fn upsert_f16(&mut self, id: &str, vec: &[u16]) -> bool {
        if vec.is_empty() {
            return false;
        }
        if self.dims == 0 {
            self.dims = vec.len();
        } else if vec.len() != self.dims {
            return false;
        }
        if let Some(&slot) = self.at.get(id) {
            let start = slot * self.dims;
            self.data[start..start + self.dims].copy_from_slice(vec);
            if !self.live[slot] {
                self.live[slot] = true;
                self.alive += 1;
            }
            return true;
        }
        let slot = self.ids.len();
        self.ids.push(id.to_owned());
        self.live.push(true);
        self.data.extend_from_slice(vec);
        self.at.insert(id.to_owned(), slot);
        self.alive += 1;
        true
    }

    pub fn upsert_bytes(&mut self, id: &str, model_id: &str, dims: usize, bytes: &[u8]) -> bool {
        if model_id.is_empty() {
            return false;
        }
        if self.model_id.is_empty() {
            self.model_id = model_id.to_owned();
        } else if self.model_id != model_id {
            return false;
        }
        let Some(vec) = decode_f16_le(bytes, dims) else {
            return false;
        };
        self.upsert_f16(id, &vec)
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let Some(slot) = self.at.remove(id) else {
            return false;
        };
        if self.live[slot] {
            self.live[slot] = false;
            self.alive = self.alive.saturating_sub(1);
            return true;
        }
        false
    }

    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.at.get(id).copied().is_some_and(|slot| self.live[slot])
    }

    #[must_use]
    pub fn cosine_with_id(&self, id: &str, query_unit: &[f32]) -> Option<f64> {
        if self.dims == 0 || query_unit.len() != self.dims {
            return None;
        }
        let slot = *self.at.get(id)?;
        if !self.live[slot] {
            return None;
        }
        let start = slot * self.dims;
        Some(dot_f16_f32(
            &self.data[start..start + self.dims],
            query_unit,
        ))
    }

    #[must_use]
    pub fn search_cosine(
        &self,
        query_unit: &[f32],
        limit: usize,
        allow: Option<&dyn Fn(&str) -> bool>,
    ) -> Vec<VectorHit> {
        if limit == 0 || self.alive == 0 || self.dims == 0 || query_unit.len() != self.dims {
            return Vec::new();
        }
        let mut scored: Vec<(f64, usize)> = Vec::new();
        for slot in 0..self.ids.len() {
            if !self.live[slot] {
                continue;
            }
            let id = self.ids[slot].as_str();
            if let Some(check) = allow
                && !check(id)
            {
                continue;
            }
            let start = slot * self.dims;
            let cosine = dot_f16_f32(&self.data[start..start + self.dims], query_unit);
            if cosine.is_finite() {
                scored.push((cosine, slot));
            }
        }
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(Ordering::Equal)
                .then_with(|| self.ids[a.1].cmp(&self.ids[b.1]))
        });
        scored.truncate(limit);
        scored
            .into_iter()
            .map(|(cosine, slot)| VectorHit {
                id: self.ids[slot].clone(),
                cosine,
            })
            .collect()
    }

    #[must_use]
    pub fn nearest_by_id(
        &self,
        id: &str,
        limit: usize,
        allow: Option<&dyn Fn(&str) -> bool>,
    ) -> Vec<VectorHit> {
        if limit == 0 || self.dims == 0 {
            return Vec::new();
        }
        let Some(&slot) = self.at.get(id) else {
            return Vec::new();
        };
        if !self.live[slot] {
            return Vec::new();
        }
        let start = slot * self.dims;
        let query: Vec<f32> = self.data[start..start + self.dims]
            .iter()
            .map(|&h| f16_to_f32(h))
            .collect();
        let Some(unit) = l2_normalize(&query) else {
            return Vec::new();
        };
        let target = id.to_owned();
        let filter = |candidate: &str| {
            if candidate == target {
                return false;
            }
            allow.is_none_or(|f| f(candidate))
        };
        self.search_cosine(&unit, limit, Some(&filter))
    }

    #[must_use]
    pub fn byte_size(&self) -> u64 {
        let matrix = (self.data.capacity() as u64).saturating_mul(2);
        let id_bytes: u64 = self
            .ids
            .iter()
            .map(|id| id.capacity() as u64 + std::mem::size_of::<String>() as u64)
            .sum();
        let live_bytes = self.live.capacity() as u64;
        let map_bytes = (self.at.capacity() as u64).saturating_mul(48);
        matrix
            .saturating_add(id_bytes)
            .saturating_add(live_bytes)
            .saturating_add(map_bytes)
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
    fn scoped_cosine_search_and_model_isolation_work() {
        let mut idx = VectorIndex::new("embeddinggemma", 3);
        let a = encode_f16_le(&[1.0, 0.0, 0.0]).unwrap_or_default();
        let b = encode_f16_le(&[0.9, 0.4, 0.0]).unwrap_or_default();
        let c = encode_f16_le(&[0.0, 1.0, 0.0]).unwrap_or_default();

        assert!(idx.upsert_bytes("mem-a", "embeddinggemma", 3, &a));
        assert!(idx.upsert_bytes("mem-b", "embeddinggemma", 3, &b));
        assert!(idx.upsert_bytes("mem-c", "embeddinggemma", 3, &c));
        assert!(!idx.upsert_bytes("mem-wrong", "other-model", 3, &a));
        assert_eq!(idx.len(), 3);
        assert!(idx.byte_size() > 0);

        let query = l2_normalize(&[1.0, 0.0, 0.0]).unwrap_or_default();
        let all = idx.search_cosine(&query, 2, None);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "mem-a");
        assert!(all[0].cosine > 0.99);
        assert_eq!(all[1].id, "mem-b");

        let scoped = idx.search_cosine(&query, 2, Some(&|id| id != "mem-a"));
        assert_eq!(scoped.len(), 2);
        assert_eq!(scoped[0].id, "mem-b");
        assert_eq!(scoped[1].id, "mem-c");

        let near = idx.nearest_by_id("mem-a", 2, None);
        assert_eq!(near.len(), 2);
        assert_eq!(near[0].id, "mem-b");

        assert!(idx.remove("mem-a"));
        assert!(!idx.contains("mem-a"));
        assert_eq!(idx.len(), 2);
    }
}
