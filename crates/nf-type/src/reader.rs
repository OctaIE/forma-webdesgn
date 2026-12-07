//! Bounds-checked big-endian reader for font tables.

#[derive(Clone, Copy)]
pub struct R<'a> {
    pub d: &'a [u8],
    pub p: usize,
}

pub type Res<T> = Result<T, String>;

impl<'a> R<'a> {
    pub fn new(d: &'a [u8]) -> Self {
        Self { d, p: 0 }
    }
    pub fn at(d: &'a [u8], p: usize) -> Self {
        Self { d, p }
    }
    pub fn u8(&mut self) -> Res<u8> {
        let v = *self.d.get(self.p).ok_or("font data truncated")?;
        self.p += 1;
        Ok(v)
    }
    pub fn i8(&mut self) -> Res<i8> {
        Ok(self.u8()? as i8)
    }
    pub fn u16(&mut self) -> Res<u16> {
        let s = self.d.get(self.p..self.p + 2).ok_or("font data truncated")?;
        self.p += 2;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    pub fn i16(&mut self) -> Res<i16> {
        Ok(self.u16()? as i16)
    }
    pub fn u32(&mut self) -> Res<u32> {
        let s = self.d.get(self.p..self.p + 4).ok_or("font data truncated")?;
        self.p += 4;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub fn i32(&mut self) -> Res<i32> {
        Ok(self.u32()? as i32)
    }
    /// 16.16 fixed.
    pub fn fixed(&mut self) -> Res<f64> {
        Ok(self.i32()? as f64 / 65536.0)
    }
    /// 2.14 fixed.
    pub fn f2dot14(&mut self) -> Res<f64> {
        Ok(self.i16()? as f64 / 16384.0)
    }
    pub fn tag(&mut self) -> Res<[u8; 4]> {
        let s = self.d.get(self.p..self.p + 4).ok_or("font data truncated")?;
        self.p += 4;
        Ok([s[0], s[1], s[2], s[3]])
    }
    pub fn skip(&mut self, n: usize) {
        self.p += n;
    }
    pub fn bytes(&mut self, n: usize) -> Res<&'a [u8]> {
        let s = self.d.get(self.p..self.p + n).ok_or("font data truncated")?;
        self.p += n;
        Ok(s)
    }
}
