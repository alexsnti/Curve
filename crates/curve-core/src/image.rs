//! Buffer image RGB f32 linéaire, planar : 3 plans (R,G,B), rangée-major.

#[derive(Debug, Clone)]
pub struct Image3 {
    pub w: u32,
    pub h: u32,
    /// 3 * h * w valeurs, planar : plan R, puis G, puis B.
    pub data: Vec<f32>,
}

impl Image3 {
    pub fn new(w: u32, h: u32) -> Self {
        Image3 { w, h, data: vec![0.0; 3 * (w as usize) * (h as usize)] }
    }

    /// Nombre de pixels par plan.
    pub fn plane_len(&self) -> usize {
        (self.w as usize) * (self.h as usize)
    }

    /// Vues immuables des trois plans (R, G, B).
    pub fn planes(&self) -> (&[f32], &[f32], &[f32]) {
        let n = self.plane_len();
        (&self.data[0..n], &self.data[n..2 * n], &self.data[2 * n..3 * n])
    }

    /// Construit depuis un buffer RGB16 entrelacé (RGBRGB...), valeurs 0..=65535.
    pub fn from_rgb16(w: u32, h: u32, interleave: &[u16]) -> Self {
        let n = (w as usize) * (h as usize);
        assert_eq!(interleave.len(), 3 * n, "rgb16 buffer size mismatch");
        let mut img = Image3::new(w, h);
        for i in 0..n {
            img.data[i] = interleave[3 * i] as f32 / 65535.0;
            img.data[n + i] = interleave[3 * i + 1] as f32 / 65535.0;
            img.data[2 * n + i] = interleave[3 * i + 2] as f32 / 65535.0;
        }
        img
    }

    /// Sérialise en RGB16 entrelacé (valeur * déjà encodée pour la sortie, clamp 0..1).
    pub fn to_rgb16(&self) -> Vec<u16> {
        let n = (self.w as usize) * (self.h as usize);
        let mut out = vec![0u16; 3 * n];
        for i in 0..n {
            out[3 * i] = (self.data[i].clamp(0.0, 1.0) * 65535.0).round() as u16;
            out[3 * i + 1] = (self.data[n + i].clamp(0.0, 1.0) * 65535.0).round() as u16;
            out[3 * i + 2] = (self.data[2 * n + i].clamp(0.0, 1.0) * 65535.0).round() as u16;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_rgb16() {
        let inter: Vec<u16> = (0..300u16).map(|v| v * 61).collect();
        let img = Image3::from_rgb16(10, 10, &inter);
        let back = img.to_rgb16();
        // tolérance d'arrondi 8 bits -> 16 bits
        for (a, b) in inter.iter().zip(back.iter()) {
            assert!(a.abs_diff(*b) <= 1);
        }
    }
}
