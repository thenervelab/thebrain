//! Times signature verification inside wasmtime 8.0.1, the engine the node runs the runtime in.
use std::time::Instant;
use wasmtime::{Config, Engine, Instance, Module, OptLevel, Store};

fn main() {
	let path = std::env::args().nth(1).expect("usage: runner <guest.wasm> [iterations]");
	let n: u32 = std::env::args().nth(2).map_or(2_000, |s| s.parse().unwrap());

	let mut config = Config::new();
	config.cranelift_opt_level(OptLevel::Speed);
	config.wasm_simd(false); // the runtime is built without SIMD
	let engine = Engine::new(&config).unwrap();
	let module = Module::from_file(&engine, &path).unwrap();
	let mut store = Store::new(&engine, ());
	let instance = Instance::new(&mut store, &module, &[]).unwrap();

	println!("{n} verifications each (SLH-DSA: n/10), wasmtime 8.0.1, cranelift speed, no SIMD\n");
	println!("{:<30} {:>12} {:>10}", "scheme", "µs/verify", "vs ed25519");
	let mut base = 0.0;
	for (name, label) in [
		("ed25519", "ed25519 (ed25519-zebra)"),
		("fips204", "ML-DSA-65 (fips204 0.5.0)"),
		("mldsa", "ML-DSA-65 (ml-dsa 0.1.2)"),
		("slh_sha2_128s", "SLH-DSA-SHA2-128s (fips205)"),
		("slh_shake_128s", "SLH-DSA-SHAKE-128s (fips205)"),
		("slh_sha2_128f", "SLH-DSA-SHA2-128f (fips205)"),
	] {
		// SLH-DSA verifies are ~10-100x slower; fewer iterations keep the run short.
		let n = if name.starts_with("slh") { (n / 10).max(10) } else { n };
		let prepare = instance
			.get_typed_func::<(), u32>(&mut store, &format!("prepare_{name}"))
			.unwrap();
		let bench = instance.get_typed_func::<u32, u32>(&mut store, &format!("bench_{name}")).unwrap();
		prepare.call(&mut store, ()).unwrap();
		assert_eq!(bench.call(&mut store, 10).unwrap(), 10, "{name}: signature did not verify");
		let t = Instant::now();
		let ok = bench.call(&mut store, n).unwrap();
		let us = t.elapsed().as_secs_f64() * 1e6 / n as f64;
		assert_eq!(ok, n);
		if name == "ed25519" {
			base = us;
		}
		println!("{label:<30} {us:>12.1} {:>9.1}x", us / base);
	}

	// ML-DSA-65 signs the full transaction payload, so verify cost grows with its length.
	println!("\nML-DSA-65 (fips204) by signed message length");
	println!("{:>12} {:>12}", "bytes", "µs/verify");
	let prepare = instance.get_typed_func::<u32, u32>(&mut store, "prepare_fips204_len").unwrap();
	let bench = instance.get_typed_func::<u32, u32>(&mut store, "bench_fips204_len").unwrap();
	let mut points = vec![];
	for len in [100u32, 1_000, 10_000, 100_000, 1_000_000, 3_932_160] {
		prepare.call(&mut store, len).unwrap();
		assert_eq!(bench.call(&mut store, 2).unwrap(), 2, "len {len}: did not verify");
		let iters = ((n as u64 * 1_000 / (len as u64 + 1_000)) as u32).max(5);
		let t = Instant::now();
		assert_eq!(bench.call(&mut store, iters).unwrap(), iters);
		let us = t.elapsed().as_secs_f64() * 1e6 / iters as f64;
		points.push((len as f64, us));
		println!("{len:>12} {us:>12.1}");
	}
	// Least-squares fit: µs = base + per_byte * len.
	let k = points.len() as f64;
	let (sx, sy) = points.iter().fold((0.0, 0.0), |(a, b), (x, y)| (a + x, b + y));
	let (sxx, sxy) = points.iter().fold((0.0, 0.0), |(a, b), (x, y)| (a + x * x, b + x * y));
	let per_byte = (k * sxy - sx * sy) / (k * sxx - sx * sx);
	let base = (sy - per_byte * sx) / k;
	println!("fit: {base:.1} µs + {:.2} ns/byte", per_byte * 1_000.0);
}
