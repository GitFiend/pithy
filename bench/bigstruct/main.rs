// A large struct passed read-only to a function called for every particle
// of every step. See main.pithy.

struct Params {
    weights: [f64; 32],
    gravity: f64,
    drag: f64,
    bounce: f64,
}

#[derive(Clone, Copy)]
struct Particle {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    kind: usize,
}

const COUNT: usize = 20_000;
const STEPS: usize = 4_000;

fn force(p: &Params, q: &Particle, dt: f64) -> f64 {
    let w = p.weights[q.kind];
    let mut f = -p.gravity * w * dt;
    f -= p.drag * q.vy * dt;
    if q.y + q.vy * dt < 0.0 {
        f -= (1.0 + p.bounce) * q.vy;
    }
    f
}

fn step(p: &Params, ps: &mut [Particle], dt: f64) {
    for q in ps.iter_mut() {
        q.vy += force(p, q, dt);
        q.vx -= p.drag * q.vx * dt;
        q.x += q.vx * dt;
        q.y += q.vy * dt;
    }
}

fn main() {
    let mut weights = [0.0; 32];
    for (i, w) in weights.iter_mut().enumerate() {
        *w = 1.0 + (i % 5) as f64 * 0.25;
    }
    let p = Params { weights, gravity: 9.8, drag: 0.1, bounce: 0.5 };
    let mut ps = Vec::new();
    for i in 0..COUNT {
        ps.push(Particle { x: (i % 100) as f64, y: 10.0 + (i % 37) as f64, vx: 1.0, vy: 0.0, kind: i % 32 });
    }
    for _ in 0..STEPS {
        step(&p, &mut ps, 0.001);
    }
    let sum: f64 = ps.iter().map(|q| q.y).sum();
    println!("{}", (sum * 1000.0) as i64);
}
