use criterion::{black_box, criterion_group, criterion_main, Criterion, BenchmarkId};
use sha1::{Sha1, Digest};

fn bench_sha1_piece_sizes(c: &mut Criterion) {
    let mut group = c.benchmark_group("sha1_piece_hash");

    for piece_size in [16 * 1024, 256 * 1024, 1024 * 1024, 4 * 1024 * 1024] {
        let data: Vec<u8> = (0..piece_size).map(|i| (i % 256) as u8).collect();

        group.bench_with_input(
            BenchmarkId::from_parameter(format!("{}KB", piece_size / 1024)),
            &data,
            |b, data| {
                b.iter(|| {
                    let hash: [u8; 20] = Sha1::digest(black_box(data)).into();
                    black_box(hash);
                });
            },
        );
    }
    group.finish();
}

fn bench_hash_comparison(c: &mut Criterion) {
    let mut group = c.benchmark_group("hash_comparison");

    let data = vec![42u8; 1024 * 1024];
    let hash: [u8; 20] = Sha1::digest(&data).into();
    let hex_hash = hex::encode(hash);

    group.bench_function("raw_bytes_eq", |b| {
        b.iter(|| {
            let computed: [u8; 20] = Sha1::digest(black_box(&data)).into();
            black_box(computed == hash);
        });
    });

    group.bench_function("hex_string_eq", |b| {
        b.iter(|| {
            let computed: [u8; 20] = Sha1::digest(black_box(&data)).into();
            let computed_hex = hex::encode(computed);
            black_box(computed_hex == hex_hash);
        });
    });

    group.finish();
}

fn bench_piece_selection(c: &mut Criterion) {
    let mut group = c.benchmark_group("piece_selection");

    for num_pieces in [1_000, 10_000, 100_000] {
        let availability: Vec<u32> = (0..num_pieces).map(|i| (i % 50) as u32 + 1).collect();
        let states: Vec<u8> = (0..num_pieces).map(|i| if i % 3 == 0 { 0 } else { 2 }).collect();

        group.bench_with_input(
            BenchmarkId::new("min_by_key", num_pieces),
            &(num_pieces, &availability, &states),
            |b, &(n, avail, st)| {
                b.iter(|| {
                    let result = (0..n)
                        .filter(|&i| st[i] == 0)
                        .min_by_key(|&i| avail[i]);
                    black_box(result);
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("collect_and_sort", num_pieces),
            &(num_pieces, &availability, &states),
            |b, &(n, avail, st)| {
                b.iter(|| {
                    let mut candidates: Vec<(usize, u32)> = (0..n)
                        .filter(|&i| st[i] == 0)
                        .map(|i| (i, avail[i]))
                        .collect();
                    candidates.sort_by_key(|&(_, a)| a);
                    black_box(candidates.first().map(|c| c.0));
                });
            },
        );
    }
    group.finish();
}

criterion_group!(benches, bench_sha1_piece_sizes, bench_hash_comparison, bench_piece_selection);
criterion_main!(benches);
