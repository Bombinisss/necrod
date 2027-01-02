// java.util.Random as used by WorldGenParams and WorldGenTile.
pub struct Random(u64);
impl Random {
    pub fn new(seed: i64) -> Self {
        Self((seed as u64) ^ 0x5deece66d)
    }
    pub fn bits(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1 << 48) - 1);
        (self.0 >> (48 - n)) as u32
    }
    pub fn long(&mut self) -> i64 {
        (i64::from(self.bits(32)) << 32).wrapping_add(i64::from(self.bits(32) as i32))
    }
    pub fn index(&mut self, n: usize) -> usize {
        if n.is_power_of_two() {
            return ((u64::from(self.bits(31)) * n as u64) >> 31) as usize;
        }
        loop {
            let bits = self.bits(31) as usize;
            if bits < (1usize << 31) / n * n {
                return bits % n;
            }
        }
    }
}
