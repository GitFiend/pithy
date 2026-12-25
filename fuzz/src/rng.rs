//! Random choices from a seed, the same on every machine and run.

pub struct Rng(u64);

impl Rng {
  pub fn new(seed: u64) -> Rng {
    Rng(seed)
  }

  /// SplitMix64, whose nearby seeds give unrelated numbers.
  pub fn next(&mut self) -> u64 {
    self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = self.0;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
  }

  /// A number below `n`, which is not 0.
  pub fn below(&mut self, n: usize) -> usize {
    (self.next() % n as u64) as usize
  }

  pub fn percent(&mut self, p: usize) -> bool {
    self.below(100) < p
  }

  pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
    &items[self.below(items.len())]
  }
}
