//! `nvd-smi` — System Management Interface CLI for `nvdriver-macos`.
//!
//! Queries GPU telemetry via `librmapi` (`NVDUserClient` IOKit transport in live mode,
//! or [`librmapi::MockTransport`] with `--mock` for offline verification).

use librmapi::{GpuTelemetry, LibRmError, RmSession, RmTransport};
use nvd_uapi::DRIVER_VERSION;
use std::fmt::Write as _;
use std::process::ExitCode;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CliArgs {
    mock: bool,
    json: bool,
    help: bool,
}

fn parse_args<I, S>(args: I) -> Result<CliArgs, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut parsed = CliArgs::default();
    for raw in args {
        let arg = raw.as_ref();
        match arg {
            "--mock" => parsed.mock = true,
            "--json" => parsed.json = true,
            "-h" | "--help" => parsed.help = true,
            other => {
                return Err(format!("unknown argument: {other}\nRun with --help for usage."));
            }
        }
    }
    Ok(parsed)
}

fn collect_report<T: RmTransport>(session: &mut RmSession<T>) -> Result<Vec<GpuTelemetry>, LibRmError> {
    let cards = session.card_info()?;
    if cards.is_empty() {
        return Ok(Vec::new());
    }
    let _ver = session.negotiate_default_version()?;
    let h_client = session.alloc_root()?;

    let mut report = Vec::with_capacity(cards.len());
    for (idx, card) in cards.iter().enumerate() {
        let h_dev = session.alloc_device(idx as u32)?;
        let h_sub = session.alloc_subdevice(h_dev, 0)?;
        let snap = session.query_telemetry_snapshot(idx, card, h_sub);
        let _ = session.rm_free(h_dev, h_sub);
        let _ = session.rm_free(h_client, h_dev);
        report.push(snap?);
    }

    let _ = session.rm_free(0, h_client);
    Ok(report)
}

fn driver_version_str() -> &'static str {
    core::str::from_utf8(DRIVER_VERSION).unwrap_or("580.178.04")
}

fn fmt_temp(temp: Option<u32>) -> String {
    match temp {
        Some(t) => format!("{t}C"),
        None => "N/A".to_string(),
    }
}

fn fmt_power(draw_mw: Option<u32>, limit_mw: Option<u32>) -> String {
    match (draw_mw, limit_mw) {
        (Some(d), Some(l)) => format!("{:.2}W / {:.2}W", d as f64 / 1000.0, l as f64 / 1000.0),
        (Some(d), None) => format!("{:.2}W / N/A", d as f64 / 1000.0),
        (None, Some(l)) => format!("N/A / {:.2}W", l as f64 / 1000.0),
        (None, None) => "N/A".to_string(),
    }
}

fn fmt_clocks(gpc_khz: Option<u32>, mem_khz: Option<u32>) -> String {
    let gpc = gpc_khz
        .map(|k| format!("{} MHz", k / 1000))
        .unwrap_or_else(|| "N/A".to_string());
    let mem = mem_khz
        .map(|k| format!("{} MHz", k / 1000))
        .unwrap_or_else(|| "N/A".to_string());
    format!("GPC {gpc} | Mem {mem}")
}

fn fmt_util(gpu_pct: Option<u32>, mem_pct: Option<u32>) -> String {
    let g = gpu_pct
        .map(|p| format!("{p}%"))
        .unwrap_or_else(|| "N/A".to_string());
    let m = mem_pct
        .map(|p| format!("{p}%"))
        .unwrap_or_else(|| "N/A".to_string());
    format!("GPU {g} | Mem {m}")
}

fn fmt_row(inner: &str) -> String {
    format!("| {:<100} |", inner)
}

fn render_table(mode: &str, gpus: &[GpuTelemetry]) -> String {
    let mut out = String::new();
    let ver = driver_version_str();
    let border = "+------------------------------------------------------------------------------------------------------+";
    let _ = writeln!(out, "{border}");
    let header_line = format!(
        "NVD-SMI {:<10} Driver Version: {:<14} Transport: {}",
        env!("CARGO_PKG_VERSION"),
        ver,
        mode
    );
    let _ = writeln!(out, "{}", fmt_row(&header_line));
    let _ = writeln!(out, "{border}");
    let cols_header = format!(
        "{:<3} {:<24} {:<15} {:<10} {:<13} {:<6} {}",
        "GPU", "Name", "Arch (Chip)", "PCI ID", "Bus-Id", "Temp", "Power Usage / Cap"
    );
    let _ = writeln!(out, "{}", fmt_row(&cols_header));
    let _ = writeln!(out, "{border}");

    if gpus.is_empty() {
        let _ = writeln!(out, "{}", fmt_row("No NVIDIA GPUs detected."));
        let _ = writeln!(out, "{border}");
        return out;
    }

    for g in gpus {
        let arch_chip = format!("{} ({})", g.arch_name, g.short_name);
        let pci_id = format!("{:04x}:{:04x}", g.vendor_id, g.device_id);
        let bus_id = format!("{:04x}:{:02x}:{:02x}.{:x}", g.domain, g.bus, g.slot, g.function);
        let temp = fmt_temp(g.temperature_c);
        let pwr = fmt_power(g.power_draw_mw, g.power_limit_mw);
        let vram = format!("{}MiB / {}MiB", g.fb.used_mib(), g.fb.total_mib());
        let clocks = fmt_clocks(g.gpc_clock_khz, g.mem_clock_khz);
        let util = fmt_util(g.gpu_util_pct, g.mem_util_pct);

        let summary = format!(
            "{:<3} {:<24} {:<15} {:<10} {:<13} {:<6} {}",
            g.index, g.name, arch_chip, pci_id, bus_id, temp, pwr
        );
        let _ = writeln!(out, "{}", fmt_row(&summary));
        let detail = format!("    VRAM: {vram}   Clocks: {clocks}   Util: {util}");
        let _ = writeln!(out, "{}", fmt_row(&detail));
        let _ = writeln!(out, "{border}");
    }
    out
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn opt_u32_json(v: Option<u32>) -> String {
    match v {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    }
}

fn opt_watts_json(mw: Option<u32>) -> String {
    match mw {
        Some(n) => format!("{:.2}", n as f64 / 1000.0),
        None => "null".to_string(),
    }
}

fn render_json(mode: &str, gpus: &[GpuTelemetry]) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"driver_version\": {},", json_escape(driver_version_str()));
    let _ = writeln!(out, "  \"mode\": {},", json_escape(mode));
    out.push_str("  \"gpus\": [");
    if gpus.is_empty() {
        out.push_str("]\n}\n");
        return out;
    }
    out.push('\n');
    for (idx, g) in gpus.iter().enumerate() {
        let pci_id = format!("{:04x}:{:04x}", g.vendor_id, g.device_id);
        let bus_id = format!("{:04x}:{:02x}:{:02x}.{:x}", g.domain, g.bus, g.slot, g.function);
        out.push_str("    {\n");
        let _ = writeln!(out, "      \"index\": {},", g.index);
        let _ = writeln!(out, "      \"name\": {},", json_escape(&g.name));
        let _ = writeln!(out, "      \"short_name\": {},", json_escape(&g.short_name));
        let _ = writeln!(out, "      \"arch\": {},", json_escape(&g.arch_name));
        let _ = writeln!(out, "      \"arch_code\": \"0x{:x}\",", g.architecture);
        let _ = writeln!(out, "      \"implementation\": \"0x{:x}\",", g.implementation);
        let _ = writeln!(out, "      \"pci_id\": {},", json_escape(&pci_id));
        let _ = writeln!(out, "      \"bus_id\": {},", json_escape(&bus_id));
        let _ = writeln!(out, "      \"vram_total_mib\": {},", g.fb.total_mib());
        let _ = writeln!(out, "      \"vram_used_mib\": {},", g.fb.used_mib());
        let _ = writeln!(out, "      \"vram_free_mib\": {},", g.fb.free_mib());
        let _ = writeln!(out, "      \"vram_bus_width_bits\": {},", g.fb.bus_width_bits);
        let _ = writeln!(out, "      \"bar1_mib\": {},", u64::from(g.fb.bar1_kib) / 1024);
        let _ = writeln!(out, "      \"temperature_c\": {},", opt_u32_json(g.temperature_c));
        let _ = writeln!(out, "      \"power_draw_w\": {},", opt_watts_json(g.power_draw_mw));
        let _ = writeln!(out, "      \"power_limit_w\": {},", opt_watts_json(g.power_limit_mw));
        let _ = writeln!(
            out,
            "      \"clock_graphics_mhz\": {},",
            opt_u32_json(g.gpc_clock_khz.map(|k| k / 1000))
        );
        let _ = writeln!(
            out,
            "      \"clock_memory_mhz\": {},",
            opt_u32_json(g.mem_clock_khz.map(|k| k / 1000))
        );
        let _ = writeln!(out, "      \"util_gpu_pct\": {},", opt_u32_json(g.gpu_util_pct));
        let _ = writeln!(out, "      \"util_mem_pct\": {}", opt_u32_json(g.mem_util_pct));
        let comma = if idx + 1 < gpus.len() { "," } else { "" };
        let _ = writeln!(out, "    }}{comma}");
    }
    out.push_str("  ]\n}\n");
    out
}

fn print_help() {
    println!(
        "nvd-smi {} — nvdriver-macos GPU System Management Interface\n\n\
         USAGE:\n    nvd-smi [OPTIONS]\n\n\
         OPTIONS:\n    --mock        Use offline MockTransport (simulates RTX 2060 TU106 10de:1f08)\n    \
         --json        Output GPU telemetry as JSON\n    \
         -h, --help    Show this help message",
        env!("CARGO_PKG_VERSION")
    );
}

fn run_with_args(args: CliArgs) -> Result<String, (String, ExitCode)> {
    let gpus = if args.mock {
        let mut session = RmSession::connect_mock();
        collect_report(&mut session).map_err(|e| (format!("nvd-smi (mock): {e}"), ExitCode::from(1)))?
    } else {
        #[cfg(target_os = "macos")]
        {
            let mut session = RmSession::connect_live().map_err(|e| {
                let msg = match e {
                    LibRmError::DriverNotLoaded => {
                        "nvd-smi: NVDCore kernel driver is not loaded (no IOKit service matched \"NVDCore\").\n\
                         Hint: load NVDCore.kext when ready, or run `nvd-smi --mock` for offline verification."
                            .to_string()
                    }
                    other => format!("nvd-smi: failed to connect to NVDCore: {other}"),
                };
                (msg, ExitCode::from(1))
            })?;
            collect_report(&mut session)
                .map_err(|e| (format!("nvd-smi: RM query failed: {e}"), ExitCode::from(1)))?
        }
        #[cfg(not(target_os = "macos"))]
        {
            return Err((
                "nvd-smi: live IOKit transport is only supported on macOS; pass --mock for offline mode."
                    .to_string(),
                ExitCode::from(1),
            ));
        }
    };

    let mode = if args.mock { "mock" } else { "live-iokit" };
    if args.json {
        Ok(render_json(mode, &gpus))
    } else {
        Ok(render_table(mode, &gpus))
    }
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("nvd-smi: {msg}");
            return ExitCode::from(2);
        }
    };

    if args.help {
        print_help();
        return ExitCode::SUCCESS;
    }

    match run_with_args(args) {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err((err_msg, code)) => {
            eprintln!("{err_msg}");
            code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_arg_parsing() {
        assert_eq!(parse_args::<[&str; 0], _>([]).unwrap(), CliArgs::default());
        assert_eq!(
            parse_args(["--mock", "--json"]).unwrap(),
            CliArgs {
                mock: true,
                json: true,
                help: false,
            }
        );
        assert!(parse_args(["--bogus"]).is_err());
    }

    #[test]
    fn mock_table_output_contains_expected_rtx2060_fields() {
        let out = run_with_args(CliArgs {
            mock: true,
            json: false,
            help: false,
        })
        .unwrap();
        assert!(out.contains("NVIDIA GeForce RTX 2060"), "{out}");
        assert!(out.contains("Turing (TU106)"), "{out}");
        assert!(out.contains("10de:1f08"), "{out}");
        assert!(out.contains("0000:01:00.0"), "{out}");
        assert!(out.contains("42C"), "{out}");
        assert!(out.contains("18.50W / 160.00W"), "{out}");
        assert!(out.contains("6144MiB"), "{out}");
        assert!(out.contains("GPC 1365 MHz | Mem 7000 MHz"), "{out}");
        assert!(out.contains("GPU 3% | Mem 5%"), "{out}");
    }

    #[test]
    fn mock_json_output_is_well_formed() {
        let out = run_with_args(CliArgs {
            mock: true,
            json: true,
            help: false,
        })
        .unwrap();
        assert!(out.starts_with('{'));
        assert!(out.trim_end().ends_with('}'));
        assert!(out.contains("\"driver_version\": \"580.178.04\""));
        assert!(out.contains("\"mode\": \"mock\""));
        assert!(out.contains("\"name\": \"NVIDIA GeForce RTX 2060\""));
        assert!(out.contains("\"pci_id\": \"10de:1f08\""));
        assert!(out.contains("\"vram_total_mib\": 6144"));
        assert!(out.contains("\"temperature_c\": 42"));
        assert!(out.contains("\"power_draw_w\": 18.50"));
        assert!(out.contains("\"power_limit_w\": 160.00"));
        assert!(out.contains("\"clock_graphics_mhz\": 1365"));
        assert!(out.contains("\"clock_memory_mhz\": 7000"));
    }

    #[test]
    fn json_escape_handles_special_chars() {
        assert_eq!(json_escape("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
    }
}
