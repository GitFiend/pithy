// Word frequency over a generated text of 8 million words. See
// main.pithy. The keys borrow the text, `HashMap<&str, i64>`, as
// idiomatic Rust writes it; the hasher is the standard library's.

use std::collections::HashMap;

const VOCABULARY: usize = 4096;
const WORDS: usize = 8_000_000;

const SYLLABLES: [&str; 16] =
    ["ka", "lo", "mi", "nu", "pe", "ra", "si", "to", "va", "we", "xi", "yo", "za", "be", "du", "fo"];

fn vocabulary() -> Vec<String> {
    (0..VOCABULARY)
        .map(|k| {
            let mut w = format!("{}{}{}", SYLLABLES[k % 16], SYLLABLES[k / 16 % 16], SYLLABLES[k / 256]);
            if k % 3 == 0 {
                w += SYLLABLES[k % 7];
            }
            w
        })
        .collect()
}

fn text(words: &[String]) -> String {
    let mut state: u64 = 12345;
    let mut t = String::new();
    for _ in 0..WORDS {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let r = (state >> 33) as i64;
        let k = (r % 4096) * (r / 4096 % 4096) / 4096;
        t += &words[k as usize];
        t += " ";
    }
    t
}

fn main() {
    let t = text(&vocabulary());
    let mut counts: HashMap<&str, i64> = HashMap::new();
    for word in t.split(' ').filter(|w| !w.is_empty()) {
        *counts.entry(word).or_insert(0) += 1;
    }
    let (mut best, mut best_count) = ("", 0);
    for (&word, &n) in &counts {
        if n > best_count || (n == best_count && word < best) {
            best = word;
            best_count = n;
        }
    }
    println!("{}", counts.len());
    println!("{best} {best_count}");
}
