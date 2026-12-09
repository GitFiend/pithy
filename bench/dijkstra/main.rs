// Dijkstra's shortest paths on a 700 by 700 grid, with a hand-written
// binary heap. See main.pithy.

const SIZE: i64 = 700;
const ROUNDS: u64 = 10;

#[derive(Clone, Copy)]
struct Entry {
    dist: i64,
    node: i64,
}

fn push_entry(heap: &mut Vec<Entry>, e: Entry) {
    heap.push(e);
    let mut i = heap.len() - 1;
    while i > 0 {
        let parent = (i - 1) / 2;
        if heap[parent].dist <= heap[i].dist {
            break;
        }
        heap.swap(parent, i);
        i = parent;
    }
}

fn pop_entry(heap: &mut Vec<Entry>) -> Entry {
    let top = heap[0];
    let Some(last) = heap.pop() else { return top };
    if heap.is_empty() {
        return top;
    }
    heap[0] = last;
    let mut i = 0;
    loop {
        let l = 2 * i + 1;
        let r = l + 1;
        let mut smallest = i;
        if l < heap.len() && heap[l].dist < heap[smallest].dist {
            smallest = l;
        }
        if r < heap.len() && heap[r].dist < heap[smallest].dist {
            smallest = r;
        }
        if smallest == i {
            break;
        }
        heap.swap(smallest, i);
        i = smallest;
    }
    top
}

fn costs(size: i64, seed: u64) -> Vec<i64> {
    let mut state = seed;
    let mut cost = Vec::new();
    for _ in 0..size * size {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        cost.push(((state >> 33) % 9 + 1) as i64);
    }
    cost
}

fn shortest(cost: &[i64], size: i64) -> i64 {
    let n = (size * size) as usize;
    let mut dist = vec![i64::MAX; n];
    let mut heap = Vec::new();
    dist[0] = 0;
    push_entry(&mut heap, Entry { dist: 0, node: 0 });
    while !heap.is_empty() {
        let e = pop_entry(&mut heap);
        if e.dist > dist[e.node as usize] {
            continue;
        }
        let (r, c) = (e.node / size, e.node % size);
        for k in 0..4 {
            let (mut nr, mut nc) = (r, c);
            match k {
                0 => nr -= 1,
                1 => nr += 1,
                2 => nc -= 1,
                _ => nc += 1,
            }
            if nr < 0 || nr >= size || nc < 0 || nc >= size {
                continue;
            }
            let next = (nr * size + nc) as usize;
            let d = e.dist + cost[next];
            if d < dist[next] {
                dist[next] = d;
                push_entry(&mut heap, Entry { dist: d, node: next as i64 });
            }
        }
    }
    dist[n - 1]
}

fn main() {
    let mut total = 0;
    for round in 0..ROUNDS {
        let cost = costs(SIZE, round + 7);
        let d = shortest(&cost, SIZE);
        println!("{d}");
        total += d;
    }
    println!("{total}");
}
