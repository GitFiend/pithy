// Conway's Game of Life on a 512 by 512 wrapping grid. See main.pithy.

const SIZE: usize = 512;
const GENERATIONS: usize = 300;

fn seeded(size: usize) -> Vec<Vec<u8>> {
    let mut state: u64 = 42;
    let mut grid = Vec::new();
    for _ in 0..size {
        let mut row = Vec::new();
        for _ in 0..size {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            row.push(if (state >> 33) % 3 == 0 { 1u8 } else { 0u8 });
        }
        grid.push(row);
    }
    grid
}

fn step(cur: &[Vec<u8>], next: &mut [Vec<u8>]) {
    let n = cur.len();
    for r in 0..n {
        let up = (r + n - 1) % n;
        let down = (r + 1) % n;
        for c in 0..n {
            let left = (c + n - 1) % n;
            let right = (c + 1) % n;
            let alive = cur[up][left] + cur[up][c] + cur[up][right] + cur[r][left] + cur[r][right]
                + cur[down][left] + cur[down][c] + cur[down][right];
            next[r][c] = if alive == 3 || (alive == 2 && cur[r][c] == 1) { 1 } else { 0 };
        }
    }
}

fn main() {
    let mut cur = seeded(SIZE);
    let mut next = seeded(SIZE);
    for _ in 0..GENERATIONS {
        step(&cur, &mut next);
        std::mem::swap(&mut cur, &mut next);
    }
    let live: i64 = cur.iter().flatten().map(|&c| c as i64).sum();
    println!("{live}");
}
