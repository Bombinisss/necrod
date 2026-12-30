//! Edit only the hairstyle fields in HumanVisual.save. Skin, body hair,
//! wounds, stains, textures and body overlays remain byte-for-byte intact.
use super::{ItemVisual, Reader, put_utf};

type Rgb = [u8; 3];

#[derive(Debug, Clone)]
pub struct Grooming {
    pub hair: Option<String>,
    pub beard: Option<String>,
    pub loose: String,
    pub hair_color: Option<Rgb>,
    pub beard_color: Option<Rgb>,
    pub natural_hair: Option<Rgb>,
    pub natural_beard: Option<Rgb>,
    flags: u8,
    flags2: u8,
    skin: Vec<u8>,
    body: Vec<u8>,
}

impl Grooming {
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let flags = r.u8().ok()?;
        let hair_color = if flags & 4 != 0 {
            Some(r.take(3).ok()?.try_into().ok()?)
        } else {
            None
        };
        let beard_color = if flags & 2 != 0 {
            Some(r.take(3).ok()?.try_into().ok()?)
        } else {
            None
        };
        let start = r.consumed();
        if flags & 8 != 0 {
            r.take(3).ok()?;
        }
        r.take(3).ok()?;
        if flags & 64 != 0 {
            r.utf().ok()?;
        }
        let skin = bytes[start..r.consumed()].to_vec();
        let beard = if flags & 16 != 0 {
            Some(r.utf().ok()?)
        } else {
            None
        };
        let hair = if flags & 32 != 0 {
            Some(r.utf().ok()?)
        } else {
            None
        };
        let start = r.consumed();
        for _ in 0..3 {
            let count = r.u8().ok()?;
            r.take(count as usize).ok()?;
        }
        for _ in 0..r.u8().ok()? {
            ItemVisual::read(&mut r).ok()?;
        }
        let body = bytes[start..r.consumed()].to_vec();
        let loose = r.utf().ok()?;
        let flags2 = r.u8().ok()?;
        let natural_hair = if flags2 & 4 != 0 {
            Some(r.take(3).ok()?.try_into().ok()?)
        } else {
            None
        };
        let natural_beard = if flags2 & 2 != 0 {
            Some(r.take(3).ok()?.try_into().ok()?)
        } else {
            None
        };
        r.finish().ok()?;
        Some(Self {
            hair,
            beard,
            loose,
            hair_color,
            beard_color,
            natural_hair,
            natural_beard,
            flags,
            flags2,
            skin,
            body,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![
            (self.flags & !(4 | 2 | 16 | 32))
                | (self.hair_color.is_some() as u8) * 4
                | (self.beard_color.is_some() as u8) * 2
                | (self.beard.is_some() as u8) * 16
                | (self.hair.is_some() as u8) * 32,
        ];
        for rgb in [self.hair_color, self.beard_color].into_iter().flatten() {
            out.extend(rgb);
        }
        out.extend(&self.skin);
        for name in [&self.beard, &self.hair].into_iter().flatten() {
            put_utf(&mut out, name);
        }
        out.extend(&self.body);
        put_utf(&mut out, &self.loose);
        out.push(
            (self.flags2 & !6)
                | (self.natural_hair.is_some() as u8) * 4
                | (self.natural_beard.is_some() as u8) * 2,
        );
        for rgb in [self.natural_hair, self.natural_beard]
            .into_iter()
            .flatten()
        {
            out.extend(rgb);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_visual_preserves_scars_colors_overlays_and_strict_length() {
        // Stock 42.23 normalDye, frame 1651, excluding the recipient's online ID.
        let bytes = [
            62, 211, 170, 68, 149, 64, 64, 255, 255, 255, 255, 3, 255, 0, 4, 70, 117, 108, 108, 0,
            17, 71, 114, 117, 110, 103, 101, 121, 66, 101, 104, 105, 110, 100, 69, 97, 114, 115,
            18, 0, 255, 60, 255, 240, 0, 60, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 18, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 18, 0, 255, 255, 255, 255, 0, 255, 0, 0, 255, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6, 149, 64, 64, 149, 64, 64,
        ];
        let mut g = Grooming::read(&bytes).unwrap();
        assert_eq!(g.encode(), bytes);
        assert!(Grooming::read(&bytes[..bytes.len() - 1]).is_none());
        assert_eq!(g.hair.as_deref(), Some("GrungeyBehindEars"));
        assert_eq!(g.beard.as_deref(), Some("Full"));
        assert_eq!(g.hair_color, Some([211, 170, 68]));
        assert_eq!(g.natural_hair, Some([149, 64, 64]));
        g.hair = Some("Bald".into());
        g.beard = Some(String::new());
        g.hair_color = g.natural_hair;
        let next = Grooming::read(&g.encode()).unwrap();
        assert_eq!(g.body, next.body);
        assert_eq!(g.skin, next.skin);
        assert_eq!(next.beard.as_deref(), Some(""));
        assert_eq!(next.hair_color, Some([149, 64, 64]));
        let empty = super::super::default_visual();
        assert_eq!(Grooming::read(&empty).unwrap().encode(), empty);
    }
}
