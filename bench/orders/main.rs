// Orders: parse lines of comma-separated orders, some of them malformed,
// group them by customer in shared records reached from two indexes, sort
// with closures over several keys, and print a formatted report. The same
// algorithm as main.pithy, in idiomatic safe Rust: `Rc<RefCell<_>>` where
// Pithy has `Shared`, and `split` collected into a `Vec<&str>`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write;
use std::rc::Rc;

const LINES: usize = 200000;
const ROUNDS: usize = 3;
const PRODUCTS: [&str; 10] = [
    "kettle", "toaster", "lamp", "desk", "chair", "mug", "rug", "fan", "clock", "vase",
];
const REGIONS: [&str; 5] = ["north", "south", "east", "west", "central"];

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

struct Sale {
    id: i64,
    customer: String,
    product: String,
    qty: i64,
    cents: i64,
    region: String,
}

// The values are for a caller that reports them; this one only counts.
#[allow(dead_code)]
enum LineError {
    Fields(usize),
    Number(String),
}

struct Customer {
    name: String,
    orders: i64,
    spent: i64,
    products: HashMap<String, i64>,
    regions: Vec<String>,
}

// One line in 500 has a quantity that is not a number, and one in 700 has
// no price.
fn generate(r: &mut Rng) -> String {
    let mut out = String::new();
    for i in 0..LINES {
        write!(out, "{i},cust{},", r.next(5000)).unwrap();
        out.push_str(PRODUCTS[r.next(PRODUCTS.len())]);
        out.push(',');
        if r.next(500) == 0 {
            out.push('x');
        } else {
            write!(out, "{}", 1 + r.next(9)).unwrap();
        }
        if r.next(700) != 0 {
            write!(out, ",{}", 99 + r.next(20000)).unwrap();
        }
        out.push(',');
        out.push_str(REGIONS[r.next(REGIONS.len())]);
        out.push('\n');
    }
    out
}

fn number(text: &str) -> Result<i64, LineError> {
    text.parse().map_err(|_| LineError::Number(text.to_string()))
}

fn parse_line(line: &str) -> Result<Sale, LineError> {
    let parts: Vec<&str> = line.split(',').collect();
    if parts.len() != 6 {
        return Err(LineError::Fields(parts.len()));
    }
    Ok(Sale {
        id: number(parts[0])?,
        customer: parts[1].to_string(),
        product: parts[2].to_string(),
        qty: number(parts[3])?,
        cents: number(parts[4])?,
        region: parts[5].to_string(),
    })
}

// Adds to the count under a key, copying the key only when it is new.
fn bump(map: &mut HashMap<String, i64>, key: &str, n: i64) {
    match map.get_mut(key) {
        Some(count) => *count += n,
        None => {
            map.insert(key.to_string(), n);
        }
    }
}

fn money(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

// The product bought most, and the first by name of those bought as much.
fn favourite(products: &HashMap<String, i64>) -> String {
    let mut names: Vec<&String> = products.keys().collect();
    names.sort();
    let mut best = "";
    let mut most = 0;
    for name in names {
        if products[name] > most {
            best = name;
            most = products[name];
        }
    }
    best.to_string()
}

fn report(text: &str) {
    let mut customers: HashMap<String, Rc<RefCell<Customer>>> = HashMap::new();
    let mut by_region: HashMap<String, Vec<Rc<RefCell<Customer>>>> = HashMap::new();
    let mut product_qty: HashMap<String, i64> = HashMap::new();
    let (mut good, mut bad_fields, mut bad_numbers, mut last_id) = (0, 0, 0, 0);
    for line in text.split('\n') {
        if line.is_empty() {
            continue;
        }
        match parse_line(line) {
            Err(LineError::Fields(_)) => bad_fields += 1,
            Err(LineError::Number(_)) => bad_numbers += 1,
            Ok(o) => {
                good += 1;
                last_id = o.id;
                bump(&mut product_qty, &o.product, o.qty);
                let c = match customers.get(&o.customer) {
                    Some(found) => found.clone(),
                    None => {
                        let made = Rc::new(RefCell::new(Customer {
                            name: o.customer.clone(),
                            orders: 0,
                            spent: 0,
                            products: HashMap::new(),
                            regions: Vec::new(),
                        }));
                        customers.insert(o.customer.clone(), made.clone());
                        made
                    }
                };
                let mut cu = c.borrow_mut();
                cu.orders += 1;
                cu.spent += o.qty * o.cents;
                bump(&mut cu.products, &o.product, o.qty);
                if !cu.regions.contains(&o.region) {
                    cu.regions.push(o.region.clone());
                    by_region.entry(o.region.clone()).or_default().push(c.clone());
                }
            }
        }
    }
    println!(
        "orders {good}, bad fields {bad_fields}, bad numbers {bad_numbers}, last id {last_id}"
    );

    let mut all: Vec<Rc<RefCell<Customer>>> = customers.values().cloned().collect();
    all.sort_by(|a, b| {
        let (a, b) = (a.borrow(), b.borrow());
        b.spent.cmp(&a.spent).then(a.name.cmp(&b.name))
    });
    for c in &all[..10] {
        let c = c.borrow();
        println!(
            "{:<10}{:>12}{:>6}  {}",
            c.name,
            money(c.spent),
            c.orders,
            favourite(&c.products)
        );
    }

    let mut regions: Vec<&String> = by_region.keys().collect();
    regions.sort();
    for region in regions {
        let list = &by_region[region];
        let mut spent = 0;
        let mut biggest = list[0].clone();
        for c in list {
            let cb = c.borrow();
            spent += cb.spent;
            let big = biggest.borrow();
            let more = cb.spent > big.spent || (cb.spent == big.spent && cb.name < big.name);
            drop(big);
            if more {
                biggest = c.clone();
            }
        }
        println!(
            "{:<8}{:>6}{:>14}  {}",
            region,
            list.len(),
            money(spent),
            biggest.borrow().name
        );
    }

    let mut products: Vec<&String> = product_qty.keys().collect();
    products.sort_by(|a, b| product_qty[*b].cmp(&product_qty[*a]).then(a.cmp(b)));
    for p in products {
        println!("{:<8}{:>8}", p, product_qty[p]);
    }
}

fn main() {
    let mut rng = Rng { state: 7 };
    for _ in 0..ROUNDS {
        report(&generate(&mut rng));
    }
}
