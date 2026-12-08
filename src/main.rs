//! rwlocks — reader/writer stress and probe CLI.
use std::env;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

fn usage() -> ! {
    eprintln!("usage:");
    eprintln!("  rwlocks stress <threads> <iters>   mixed readers/writers correctness");
    eprintln!("  rwlocks try                     try_read/try_write demo");
    std::process::exit(2);
}

fn stress(threads: usize, iters: usize) -> ExitCode {
    let lock = Arc::new(rwlocks::RwLock::new(0u64));
    let reads = Arc::new(AtomicU64::new(0));
    let writes = Arc::new(AtomicU64::new(0));
    let start = Instant::now();
    let mut hs = Vec::new();
    for t in 0..threads {
        let lock = Arc::clone(&lock);
        let reads = Arc::clone(&reads);
        let writes = Arc::clone(&writes);
        hs.push(std::thread::spawn(move || {
            for i in 0..iters {
                if (t + i) % 4 == 0 {
                    let mut w = lock.write();
                    *w += 1;
                    writes.fetch_add(1, Ordering::Relaxed);
                } else {
                    let r = lock.read();
                    std::hint::black_box(*r);
                    reads.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    let total = *lock.read();
    let want = (0..threads * iters).filter(|i| i % 4 == 0).count() as u64
        + (0..threads)
            .map(|t| (0..iters).filter(|i| (t + i) % 4 == 0).count() as u64)
            .sum::<u64>()
        - (0..threads * iters).filter(|i| i % 4 == 0).count() as u64;
    // Expected writes: per-thread count of (t+i)%4==0
    let mut expected = 0u64;
    for t in 0..threads {
        for i in 0..iters {
            if (t + i) % 4 == 0 {
                expected += 1;
            }
        }
    }
    let _ = want;
    let elapsed = start.elapsed();
    println!(
        "threads={threads} iters={iters} writes={total} expected={expected} reads={} elapsed={elapsed:?}",
        reads.load(Ordering::Relaxed)
    );
    if total == expected {
        ExitCode::SUCCESS
    } else {
        eprintln!("rwlocks: write count mismatch");
        ExitCode::FAILURE
    }
}

fn try_lock() -> ExitCode {
    let l = rwlocks::RwLock::new(7);
    {
        let r = l.read();
        println!("read={} try_write={}", *r, l.try_write().is_some());
    }
    {
        let mut w = l.write();
        *w = 9;
        println!("write=9 try_read={}", l.try_read().is_some());
    }
    println!("final={}", *l.read());
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("stress") if args.len() == 3 => {
            let t: usize = args[1].parse().unwrap_or_else(|_| usage());
            let i: usize = args[2].parse().unwrap_or_else(|_| usage());
            stress(t, i)
        }
        Some("try") => try_lock(),
        _ => usage(),
    }
}
