// Units find their way across a grid on every core. See main.pithy.
//
// The standard library has no parallel loops, so `par_map` and `par_each`
// are written here with scoped threads, which take chunks of the size that
// Pithy's pool gives its workers. The threads start anew for each loop, and
// Pithy's wait for the next one: a tick is long enough for that not to matter.

use std::sync::Mutex;
use std::thread;

const SIZE: i64 = 200;
const UNITS: i64 = 2000;
const TICKS: i64 = 30;
const STEPS: usize = 20;
const CHANGES: i64 = 400;

fn cores() -> usize {
    thread::available_parallelism().map_or(1, |n| n.get())
}

fn chunk_size(n: usize) -> usize {
    n / (cores() * 8) + 1
}

/// Runs `f` on each job, on every core, this thread's included.
fn run_jobs<J: Send>(jobs: impl Iterator<Item = J> + Send, f: impl Fn(J) + Sync) {
    let jobs = Mutex::new(jobs);
    let work = || {
        loop {
            let job = jobs.lock().unwrap().next();
            let Some(job) = job else { return };
            f(job);
        }
    };
    thread::scope(|s| {
        for _ in 1..cores() {
            s.spawn(work);
        }
        work();
    });
}

fn par_map<T: Sync, R: Send + Default>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let mut results: Vec<R> = items.iter().map(|_| R::default()).collect();
    let chunk = chunk_size(items.len());
    run_jobs(items.chunks(chunk).zip(results.chunks_mut(chunk)), |(from, to)| {
        for (item, result) in from.iter().zip(to) {
            *result = f(item);
        }
    });
    results
}

fn par_each<T: Send>(items: &mut [T], f: impl Fn(usize, &mut T) + Sync) {
    let chunk = chunk_size(items.len());
    run_jobs(items.chunks_mut(chunk).enumerate(), |(c, items)| {
        for (i, item) in items.iter_mut().enumerate() {
            f(c * chunk + i, item);
        }
    });
}

struct Rng {
    state: u64,
}

impl Rng {
    fn below(&mut self, n: i64) -> i64 {
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.state >> 33) % n as u64) as i64
    }
}

struct Grid {
    size: i64,
    wall: Vec<bool>,
}

struct Unit {
    at: i64,
    goal: i64,
    rng: Rng,
    arrived: i64,
    stuck: i64,
    walked: i64,
}

fn find_path(grid: &Grid, start: i64, goal: i64) -> Vec<i32> {
    let mut path = Vec::new();
    if start == goal || grid.wall[goal as usize] {
        return path;
    }
    let size = grid.size;
    let mut next = vec![-1i32; (size * size) as usize];
    let mut queue: Vec<i32> = Vec::new();
    next[goal as usize] = goal as i32;
    queue.push(goal as i32);
    let mut head = 0;
    while head < queue.len() && next[start as usize] < 0 {
        let cell = queue[head] as i64;
        head += 1;
        let r = cell / size;
        let c = cell % size;
        for k in 0..4 {
            let (nr, nc) = match k {
                0 => (r - 1, c),
                1 => (r + 1, c),
                2 => (r, c - 1),
                _ => (r, c + 1),
            };
            if nr < 0 || nr >= size || nc < 0 || nc >= size {
                continue;
            }
            let to = nr * size + nc;
            if next[to as usize] >= 0 || grid.wall[to as usize] && to != start {
                continue;
            }
            next[to as usize] = cell as i32;
            queue.push(to as i32);
        }
    }
    if next[start as usize] < 0 {
        return path;
    }
    let mut at = start;
    while at != goal {
        at = next[at as usize] as i64;
        path.push(at as i32);
    }
    path
}

fn step(u: &mut Unit, path: &[i32], cells: i64) {
    if path.is_empty() {
        u.stuck += 1;
        u.goal = u.rng.below(cells);
        return;
    }
    let n = path.len().min(STEPS);
    u.at = path[n - 1] as i64;
    u.walked += n as i64;
    if u.at == u.goal {
        u.arrived += 1;
        u.goal = u.rng.below(cells);
    }
}

fn main() {
    let cells = SIZE * SIZE;
    let mut rng = Rng { state: 42 };
    let mut grid = Grid { size: SIZE, wall: Vec::new() };
    for _ in 0..cells {
        grid.wall.push(rng.below(100) < 25);
    }
    let mut units = Vec::new();
    for i in 0..UNITS {
        let at = rng.below(cells);
        let goal = rng.below(cells);
        let rng = Rng { state: i as u64 + 1 };
        units.push(Unit { at, goal, rng, arrived: 0, stuck: 0, walked: 0 });
    }

    for tick in 0..TICKS {
        let paths = par_map(&units, |u| find_path(&grid, u.at, u.goal));
        par_each(&mut units, |i, u| step(u, &paths[i], cells));

        let total: usize = paths.iter().map(|p| p.len()).sum();
        let longest = paths.iter().map(|p| p.len()).max().unwrap_or(0);
        println!("{tick}: {total} cells, longest {longest}");

        for _ in 0..CHANGES {
            let a = rng.below(cells);
            let b = rng.below(cells);
            grid.wall.swap(a as usize, b as usize);
        }
    }

    let (mut arrived, mut stuck, mut walked, mut check) = (0, 0, 0, 0u64);
    for u in &units {
        arrived += u.arrived;
        stuck += u.stuck;
        walked += u.walked;
        check = check.wrapping_mul(1000003).wrapping_add(u.at as u64);
    }
    println!("arrived {arrived}, stuck {stuck}, walked {walked}");
    println!("{check}");
}
