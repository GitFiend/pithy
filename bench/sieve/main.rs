// Sieve of Eratosthenes up to 50 million, four times over. See main.pithy.

const LIMIT: usize = 50_000_000;
const ROUNDS: usize = 4;
const BLOCK: usize = 1000;

fn sieve(n: usize) -> Vec<bool> {
    let mut prime = vec![true; n + 1];
    prime[0] = false;
    prime[1] = false;
    let mut p = 2;
    while p * p <= n {
        if prime[p] {
            let mut m = p * p;
            while m <= n {
                prime[m] = false;
                m += p;
            }
        }
        p += 1;
    }
    prime
}

fn block_counts(prime: &[bool]) -> Vec<i64> {
    let mut counts = vec![0i64; prime.len() / BLOCK + 1];
    let mut total = 0;
    for i in 0..prime.len() {
        if i % BLOCK == 0 {
            counts[i / BLOCK] = total;
        }
        if prime[i] {
            total += 1;
        }
    }
    counts
}

fn main() {
    let mut found = 0;
    let mut check: i64 = 0;
    for _ in 0..ROUNDS {
        let prime = sieve(LIMIT);
        let counts = block_counts(&prime);
        found = counts[counts.len() - 1];
        check = check.wrapping_add(counts[counts.len() / 2]);
    }
    println!("{found}");
    println!("{check}");
}
