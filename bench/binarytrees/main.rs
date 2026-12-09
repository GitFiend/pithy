// Binary trees, as in the Benchmarks Game, to depth 17. See main.pithy.
// Each node is a `Box`, as idiomatic Rust writes it, with no arena.

const MAX_DEPTH: i64 = 17;
const MIN_DEPTH: i64 = 4;

enum Tree {
    Leaf,
    Node(Box<Tree>, Box<Tree>),
}

fn bottom_up(depth: i64) -> Tree {
    if depth == 0 {
        return Tree::Node(Box::new(Tree::Leaf), Box::new(Tree::Leaf));
    }
    Tree::Node(Box::new(bottom_up(depth - 1)), Box::new(bottom_up(depth - 1)))
}

fn check(t: &Tree) -> i64 {
    match t {
        Tree::Leaf => 0,
        Tree::Node(l, r) => 1 + check(l) + check(r),
    }
}

fn main() {
    let stretch = MAX_DEPTH + 1;
    println!("stretch tree of depth {stretch}\t check: {}", check(&bottom_up(stretch)));
    let long_lived = bottom_up(MAX_DEPTH);
    let mut depth = MIN_DEPTH;
    while depth <= MAX_DEPTH {
        let iterations = 1i64 << (MAX_DEPTH - depth + MIN_DEPTH);
        let mut sum = 0;
        for _ in 0..iterations {
            sum += check(&bottom_up(depth));
        }
        println!("{iterations}\t trees of depth {depth}\t check: {sum}");
        depth += 2;
    }
    println!("long lived tree of depth {MAX_DEPTH}\t check: {}", check(&long_lived));
}
