//! Reproducible native-engine microbenchmarks for the performance review.
//!
//! Run with:
//!   cargo run -p glass-browser-core --features native-engine --example native_engine_perf --locked
//!
//! Set `GLASS_NATIVE_BENCH_ITERATIONS` to change the sample count. The example
//! runs only the local native fixture engine, never Chromium or CDP.

use glass_browser_core::native_engine::{
    NativeDocument, NativeEngine, NativeEngineConfig, NativeEngineLimits, Viewport,
};
use serde_json::json;
use std::hint::black_box;
use std::time::Instant;

const DEFAULT_ITERATIONS: usize = 25;
const MAX_ITERATIONS: usize = 5_000;

fn iterations() -> Result<usize, String> {
    let value = std::env::var("GLASS_NATIVE_BENCH_ITERATIONS")
        .ok()
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| "GLASS_NATIVE_BENCH_ITERATIONS must be an integer".to_string())
        })
        .transpose()?
        .unwrap_or(DEFAULT_ITERATIONS);
    if !(1..=MAX_ITERATIONS).contains(&value) {
        return Err(format!(
            "GLASS_NATIVE_BENCH_ITERATIONS must be between 1 and {MAX_ITERATIONS}"
        ));
    }
    Ok(value)
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    let index = ((sorted.len() as f64 * fraction).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len().saturating_sub(1));
    sorted[index]
}

fn summarize(workload: &str, iterations: usize, mut samples_ns: Vec<f64>) -> serde_json::Value {
    samples_ns.sort_by(f64::total_cmp);
    let total: f64 = samples_ns.iter().sum();
    json!({
        "workload": workload,
        "samples": iterations,
        "totalMilliseconds": total / 1_000_000.0,
        "minMicroseconds": samples_ns[0] / 1_000.0,
        "medianMicroseconds": percentile(&samples_ns, 0.5) / 1_000.0,
        "p95Microseconds": percentile(&samples_ns, 0.95) / 1_000.0,
        "maxMicroseconds": samples_ns[samples_ns.len() - 1] / 1_000.0,
    })
}

fn large_fixture(nodes: usize) -> String {
    let mut html = String::from(
        "<!doctype html><title>Native benchmark</title><style>body{margin:0;font-family:Arial}.card{padding:2px;margin:1px}.label{display:inline-block}</style><main>",
    );
    for index in 0..nodes {
        html.push_str(&format!(
            "<article class=card><span class=label>item {index}</span><p>body text {index}</p></article>"
        ));
    }
    html.push_str("</main>");
    html
}

fn opacity_fixture(groups: usize, nested: bool) -> String {
    let mut html = String::from(
        "<!doctype html><title>Opacity benchmark</title><style>body{margin:0;background:#fff}.group{width:12px;height:12px;background:#336699;opacity:0.5}.nested{width:8px;height:8px;background:#993366;opacity:0.5}</style><main>",
    );
    for index in 0..groups {
        if nested {
            html.push_str(&format!(
                "<div class=group><div class=nested><div class=nested><div class=nested>{index}</div></div></div></div>"
            ));
        } else {
            html.push_str(&format!("<div class=group>{index}</div>"));
        }
    }
    html.push_str("</main>");
    html
}

fn fixture_engine(html: &str) -> Result<NativeEngine, String> {
    fixture_engine_with_viewport(
        html,
        Viewport {
            width: 800,
            height: 600,
            device_scale_factor_milli: 1000,
        },
    )
}

fn fixture_engine_with_viewport(html: &str, viewport: Viewport) -> Result<NativeEngine, String> {
    let config = NativeEngineConfig::default()
        .with_initial_url("fixture://native-bench.test/index")
        .with_fixture("fixture://native-bench.test/index", html)
        .map_err(|error| error.to_string())?
        .with_viewport(viewport);
    let mut engine = NativeEngine::new(config).map_err(|error| error.to_string())?;
    engine.initialize().map_err(|error| error.to_string())?;
    Ok(engine)
}

async fn bench_snapshot(iterations: usize) -> Result<serde_json::Value, String> {
    let engine = fixture_engine(&large_fixture(500))?;
    for _ in 0..3 {
        black_box(engine.snapshot().map_err(|error| error.to_string())?);
    }
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        black_box(engine.snapshot().map_err(|error| error.to_string())?);
        samples.push(started.elapsed().as_nanos() as f64);
    }
    Ok(summarize(
        "snapshot_visible_text_500_nodes",
        iterations,
        samples,
    ))
}

async fn bench_navigation(iterations: usize) -> Result<serde_json::Value, String> {
    let html = large_fixture(100);
    let config = NativeEngineConfig::default()
        .with_initial_url("fixture://native-bench.test/a")
        .with_fixture("fixture://native-bench.test/a", html.as_str())
        .map_err(|error| error.to_string())?
        .with_fixture("fixture://native-bench.test/b", html.as_str())
        .map_err(|error| error.to_string())?;
    let mut engine = NativeEngine::new(config).map_err(|error| error.to_string())?;
    engine.initialize().map_err(|error| error.to_string())?;
    for url in [
        "fixture://native-bench.test/b",
        "fixture://native-bench.test/a",
    ] {
        engine.navigate(url).map_err(|error| error.to_string())?;
    }
    let mut samples = Vec::with_capacity(iterations);
    for index in 0..iterations {
        let url = if index % 2 == 0 {
            "fixture://native-bench.test/b"
        } else {
            "fixture://native-bench.test/a"
        };
        let started = Instant::now();
        black_box(engine.navigate(url).map_err(|error| error.to_string())?);
        samples.push(started.elapsed().as_nanos() as f64);
    }
    Ok(summarize(
        "navigation_commit_100_nodes",
        iterations,
        samples,
    ))
}

async fn bench_script_attribute(iterations: usize) -> Result<serde_json::Value, String> {
    let mut engine = fixture_engine(&large_fixture(100))?;
    for _ in 0..1 {
        engine
            .evaluate_async("document.querySelector('.card').setAttribute('data-tick', 'warm')")
            .await
            .map_err(|error| error.to_string())?;
    }
    let mut samples = Vec::with_capacity(iterations);
    for index in 0..iterations {
        let source =
            format!("document.querySelector('.card').setAttribute('data-tick', '{index}')");
        let started = Instant::now();
        black_box(
            engine
                .evaluate_async(source)
                .await
                .map_err(|error| error.to_string())?,
        );
        samples.push(started.elapsed().as_nanos() as f64);
    }
    Ok(summarize(
        "script_attribute_batch_100_nodes",
        iterations,
        samples,
    ))
}

fn bench_layout(
    workload: &str,
    labels: &[String],
    iterations: usize,
) -> Result<serde_json::Value, String> {
    let mut html = String::from(
        "<!doctype html><style>div{margin:1px;padding:1px}span{display:inline-block}</style><main>",
    );
    for label in labels {
        html.push_str(&format!("<div><span>{label}</span></div>"));
    }
    html.push_str("</main>");
    let document =
        NativeDocument::parse(&html, &NativeEngineLimits::default()).map_err(|e| e.to_string())?;
    let viewport_a = Viewport {
        width: 800,
        height: 600,
        device_scale_factor_milli: 1000,
    };
    let viewport_b = Viewport {
        width: 720,
        height: 540,
        device_scale_factor_milli: 1000,
    };
    black_box(document.layout(viewport_a).map_err(|e| e.to_string())?);
    let mut samples = Vec::with_capacity(iterations);
    for index in 0..iterations {
        let viewport = if index % 2 == 0 {
            viewport_b
        } else {
            viewport_a
        };
        let started = Instant::now();
        black_box(document.layout(viewport).map_err(|e| e.to_string())?);
        samples.push(started.elapsed().as_nanos() as f64);
    }
    Ok(summarize(workload, iterations, samples))
}

async fn bench_raster(
    workload: &str,
    groups: usize,
    nested: bool,
    iterations: usize,
) -> Result<serde_json::Value, String> {
    let engine = fixture_engine_with_viewport(
        &opacity_fixture(groups, nested),
        Viewport {
            width: 320,
            height: 200,
            device_scale_factor_milli: 1000,
        },
    )?;
    black_box(engine.display_list().map_err(|e| e.to_string())?);
    black_box(engine.rasterize().map_err(|e| e.to_string())?);
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        black_box(engine.rasterize().map_err(|e| e.to_string())?);
        samples.push(started.elapsed().as_nanos() as f64);
    }
    Ok(summarize(workload, iterations, samples))
}

fn form_fixture(with_state_selectors: bool) -> String {
    let selectors = if with_state_selectors {
        "input:invalid{outline:2px solid #f00} input:valid{border-color:#0f0}"
    } else {
        ""
    };
    let mut html = format!(
        "<!doctype html><style>body{{margin:0}} .card{{padding:1px;margin:1px}} {selectors}</style><main><input id=field required><div id=cards>"
    );
    for index in 0..60 {
        html.push_str(&format!(
            "<article class=card><span>item {index}</span><p>body text {index}</p></article>"
        ));
    }
    html.push_str("</div></main>");
    html
}

async fn bench_typing(iterations: usize) -> Result<Vec<serde_json::Value>, String> {
    let mut results = Vec::new();
    for (name, with_state_selectors) in [("no_state_selectors", false), ("state_selectors", true)] {
        let mut engine = fixture_engine(&form_fixture(with_state_selectors))?;
        for index in 0..2 {
            let source = format!(
                "document.getElementById('field').value = 'warm-{index}'; document.getElementById('cards').offsetHeight"
            );
            engine
                .evaluate_async(source)
                .await
                .map_err(|error| error.to_string())?;
        }
        let mut samples = Vec::with_capacity(iterations);
        for index in 0..iterations {
            let source = format!(
                "document.getElementById('field').value = 'value-{index}'; document.getElementById('cards').offsetHeight"
            );
            let started = Instant::now();
            black_box(
                engine
                    .evaluate_async(source)
                    .await
                    .map_err(|error| error.to_string())?,
            );
            samples.push(started.elapsed().as_nanos() as f64);
        }
        results.push(summarize(
            &format!("typing_form_state_{name}"),
            iterations,
            samples,
        ));
    }
    Ok(results)
}

async fn bench_js(iterations: usize) -> Result<Vec<serde_json::Value>, String> {
    let mut results = Vec::new();
    for (name, storage_entries) in [("empty_storage", 0usize), ("populated_storage", 40)] {
        let mut engine = fixture_engine(
            "<!doctype html><style>body{margin:0}#target{width:120px;height:40px}</style><main><div id=target>content</div></main>",
        )?;
        if storage_entries > 0 {
            let mut source = String::from("for (let i = 0; i < ");
            source.push_str(&storage_entries.to_string());
            source.push_str("; i++) localStorage.setItem('key' + i, 'value-' + i + '-padding-padding-padding');");
            engine
                .evaluate_async(source)
                .await
                .map_err(|error| error.to_string())?;
        }
        for (workload, source, sample_count) in [
            ("ready_state", "document.readyState", iterations),
            ("arithmetic", "1 + 1", iterations),
            (
                "geometry",
                "document.getElementById('target').getBoundingClientRect().height",
                iterations,
            ),
            (
                "mutation",
                "document.getElementById('target').setAttribute('data-tick', String(Date.now()))",
                iterations.min(50),
            ),
        ] {
            for _ in 0..2 {
                black_box(
                    engine
                        .evaluate_async(source)
                        .await
                        .map_err(|e| e.to_string())?,
                );
            }
            let mut samples = Vec::with_capacity(sample_count);
            for _ in 0..sample_count {
                let started = Instant::now();
                black_box(
                    engine
                        .evaluate_async(source)
                        .await
                        .map_err(|e| e.to_string())?,
                );
                samples.push(started.elapsed().as_nanos() as f64);
            }
            results.push(summarize(
                &format!("js_{workload}_{name}"),
                sample_count,
                samples,
            ));
        }
    }
    Ok(results)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), String> {
    let iterations = iterations()?;
    let repeated = vec!["Common repeated navigation label".to_string(); 256];
    let unique = (0..1_024)
        .map(|index| format!("Unique field label number {index}"))
        .collect::<Vec<_>>();
    let mut workloads = Vec::new();
    macro_rules! run {
        ($future:expr) => {{
            let value = $future.await?;
            workloads.push(value);
        }};
    }
    run!(bench_snapshot(iterations));
    run!(bench_navigation(iterations));
    run!(bench_script_attribute(iterations));
    workloads.push(bench_layout(
        "layout_repeated_labels_256",
        &repeated,
        iterations,
    )?);
    workloads.push(bench_layout(
        "layout_unique_labels_1024",
        &unique,
        iterations,
    )?);
    run!(bench_raster(
        "raster_opacity_sequential_64",
        64,
        false,
        iterations
    ));
    run!(bench_raster(
        "raster_opacity_nested_32",
        32,
        true,
        iterations
    ));
    workloads.extend(bench_js(iterations).await?);
    workloads.extend(bench_typing(iterations).await?);
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "nativeOnly": true,
            "iterations": iterations,
            "workloads": workloads,
        }))
        .map_err(|error| error.to_string())?
    );
    Ok(())
}
