// ECS: an entity-component system written the way a game would first write
// it. The same algorithm as main.pithy, in idiomatic safe Rust: a generic
// store per component with `Option<usize>` slots, `get` returning a
// reference, and systems as functions over `&mut World`.

const ENTITIES: usize = 20000;
const FRAMES: usize = 1000;
const SIZE: f64 = 1000.0;
const DT: f64 = 0.016;
const RANGE: f64 = 150.0;

#[derive(Clone, Copy)]
struct Vec2 {
    x: f64,
    y: f64,
}

#[derive(Clone, Copy)]
struct Entity {
    index: usize,
    generation: u64,
}

// One kind of component: `dense[i]` belongs to entity `owners[i]`, and
// `slot[e]` is where entity `e`'s is.
struct Store<T> {
    dense: Vec<T>,
    owners: Vec<usize>,
    slot: Vec<Option<usize>>,
}

impl<T> Store<T> {
    fn new() -> Self {
        Store { dense: Vec::new(), owners: Vec::new(), slot: Vec::new() }
    }

    fn insert(&mut self, e: usize, value: T) {
        if self.slot.len() <= e {
            self.slot.resize(e + 1, None);
        }
        if let Some(at) = self.slot[e] {
            self.dense[at] = value;
            return;
        }
        self.slot[e] = Some(self.dense.len());
        self.dense.push(value);
        self.owners.push(e);
    }

    fn get(&self, e: usize) -> Option<&T> {
        let at = (*self.slot.get(e)?)?;
        Some(&self.dense[at])
    }

    // Takes entity `e`'s component out, moving the last one into its slot.
    fn remove(&mut self, e: usize) {
        let Some(Some(at)) = self.slot.get(e).copied() else { return };
        self.dense.swap_remove(at);
        self.owners.swap_remove(at);
        if at < self.dense.len() {
            self.slot[self.owners[at]] = Some(at);
        }
        self.slot[e] = None;
    }
}

struct Rng {
    state: u64,
}

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.state >> 33) % n as u64) as usize
    }
}

struct World {
    generations: Vec<u64>,
    alive: Vec<bool>,
    free: Vec<usize>,
    pos: Store<Vec2>,
    vel: Store<Vec2>,
    health: Store<i64>,
    name: Store<String>,
    target: Store<Entity>,
    rng: Rng,
    spawned: u64,
    despawned: u64,
}

impl World {
    fn is_alive(&self, e: Entity) -> bool {
        self.alive[e.index] && self.generations[e.index] == e.generation
    }

    // A living entity picked at random, if one turns up in a few tries.
    fn pick(&mut self) -> Option<Entity> {
        for _ in 0..8 {
            let i = self.rng.next(self.generations.len());
            if self.alive[i] {
                return Some(Entity { index: i, generation: self.generations[i] });
            }
        }
        None
    }

    fn spawn(&mut self) {
        let index = match self.free.pop() {
            Some(i) => i,
            None => {
                self.generations.push(0);
                self.alive.push(false);
                self.generations.len() - 1
            }
        };
        self.alive[index] = true;
        self.spawned += 1;
        let p = Vec2 { x: self.rng.next(1000) as f64, y: self.rng.next(1000) as f64 };
        self.pos.insert(index, p);
        if self.rng.next(10) != 0 {
            let v = Vec2 {
                x: (self.rng.next(201) as i64 - 100) as f64,
                y: (self.rng.next(201) as i64 - 100) as f64,
            };
            self.vel.insert(index, v);
        }
        let h = 50 + self.rng.next(51) as i64;
        self.health.insert(index, h);
        if self.rng.next(3) == 0 {
            let name = format!("unit-{}-{}", self.generations[index], index);
            self.name.insert(index, name);
        }
        if self.rng.next(2) == 0 {
            if let Some(t) = self.pick() {
                self.target.insert(index, t);
            }
        }
    }

    fn despawn(&mut self, e: usize) {
        self.pos.remove(e);
        self.vel.remove(e);
        self.health.remove(e);
        self.name.remove(e);
        self.target.remove(e);
        self.alive[e] = false;
        self.generations[e] += 1;
        self.free.push(e);
        self.despawned += 1;
    }
}

fn movement(w: &mut World) {
    for (i, p) in w.pos.dense.iter_mut().enumerate() {
        let Some(v) = w.vel.get(w.pos.owners[i]) else { continue };
        p.x += v.x * DT;
        p.y += v.y * DT;
        if p.x < 0.0 {
            p.x += SIZE;
        } else if p.x >= SIZE {
            p.x -= SIZE;
        }
        if p.y < 0.0 {
            p.y += SIZE;
        } else if p.y >= SIZE {
            p.y -= SIZE;
        }
    }
}

fn damage(w: &mut World) {
    for i in 0..w.target.dense.len() {
        let attacker = w.target.owners[i];
        let mut t = w.target.dense[i];
        if !w.is_alive(t) {
            let Some(other) = w.pick() else { continue };
            w.target.dense[i] = other;
            t = other;
        }
        let Some(&a) = w.pos.get(attacker) else { continue };
        let Some(&b) = w.pos.get(t.index) else { continue };
        let dx = a.x - b.x;
        let dy = a.y - b.y;
        if dx * dx + dy * dy < RANGE * RANGE {
            let at = w.health.slot[t.index].unwrap();
            w.health.dense[at] -= 30;
        } else if w.rng.next(4) == 0 {
            // Out of range: look for another.
            if let Some(other) = w.pick() {
                w.target.dense[i] = other;
            }
        }
    }
}

fn regen(w: &mut World) {
    for h in &mut w.health.dense {
        if *h < 100 {
            *h += 1;
        }
    }
}

fn cleanup(w: &mut World) {
    let dead: Vec<usize> = (w.health.dense.iter().enumerate())
        .filter(|(_, h)| **h <= 0)
        .map(|(i, _)| w.health.owners[i])
        .collect();
    for e in dead {
        w.despawn(e);
    }
}

// The length of the names of the healthy entities whose names end in 7.
fn roll_call(w: &World) -> usize {
    let mut total = 0;
    for (i, name) in w.name.dense.iter().enumerate() {
        let Some(&h) = w.health.get(w.name.owners[i]) else { continue };
        if h > 50 && name.ends_with('7') {
            total += name.len();
        }
    }
    total
}

fn main() {
    let mut w = World {
        generations: Vec::new(),
        alive: Vec::new(),
        free: Vec::new(),
        pos: Store::new(),
        vel: Store::new(),
        health: Store::new(),
        name: Store::new(),
        target: Store::new(),
        rng: Rng { state: 11 },
        spawned: 0,
        despawned: 0,
    };
    for _ in 0..ENTITIES {
        w.spawn();
    }
    let mut names = 0;
    for frame in 0..FRAMES {
        movement(&mut w);
        damage(&mut w);
        regen(&mut w);
        cleanup(&mut w);
        while w.pos.dense.len() < ENTITIES {
            w.spawn();
        }
        if frame % 10 == 0 {
            names += roll_call(&w);
        }
    }
    let (mut xs, mut ys) = (0i64, 0i64);
    for p in &w.pos.dense {
        xs += (p.x * 100.0) as i64;
        ys += (p.y * 100.0) as i64;
    }
    let health: i64 = w.health.dense.iter().sum();
    println!("spawned {}, despawned {}, ids {}", w.spawned, w.despawned, w.generations.len());
    println!("positions {xs} {ys}");
    println!("health {health}, targets {}, names {names}", w.target.dense.len());
}
