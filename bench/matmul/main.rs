// Matrix multiply: two 1000 by 1000 matrices of `f64`. See main.pithy.

const N: usize = 1000;

fn matrix(n: usize, seed: usize) -> Vec<f64> {
    let mut m = Vec::with_capacity(n * n);
    for i in 0..n {
        for j in 0..n {
            m.push(((i * j + seed) % 7) as f64);
        }
    }
    m
}

fn multiply(a: &[f64], b: &[f64], n: usize) -> Vec<f64> {
    let mut c = vec![0.0; n * n];
    for i in 0..n {
        for k in 0..n {
            let aik = a[i * n + k];
            for j in 0..n {
                c[i * n + j] += aik * b[k * n + j];
            }
        }
    }
    c
}

fn main() {
    let a = matrix(N, 1);
    let b = matrix(N, 3);
    let c = multiply(&a, &b, N);
    let sum: f64 = c.iter().sum();
    println!("{}", sum as i64);
    println!("{}", c[N * N - 1] as i64);
}
