use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

fn prompt(s: &str, default: Option<&str>) -> String {
    use std::io::{stdin, stdout, Write};
    print!("{}", s);
    if let Some(d) = default { print!(" [{}]", d); }
    print!(": ");
    stdout().flush().unwrap();
    let mut input = String::new();
    stdin().read_line(&mut input).unwrap();
    let t = input.trim();
    if t.is_empty() {
        if let Some(d) = default { d.to_string() } else { "".to_string() }
    } else {
        t.to_string()
    }
}

#[derive(Serialize)]
struct RpcRequest<'a> {
    jsonrpc: &'a str,
    id: &'a str,
    method: &'a str,
    params: serde_json::Value,
}

#[derive(Deserialize)]
struct RpcResponse {
    jsonrpc: Option<String>,
    id: Option<String>,
    result: Option<serde_json::Value>,
    error: Option<serde_json::Value>,
}

fn monerod_rpc(host: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
    let client = Client::builder().timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?;
    let req = RpcRequest { jsonrpc: "2.0", id: "0", method, params };
    let resp = client.post(host)
        .json(&req)
        .send().map_err(|e| e.to_string())?;
    let rpc: RpcResponse = resp.json().map_err(|e| e.to_string())?;
    if let Some(err) = rpc.error {
        Err(format!("RPC error: {}", err))
    } else if let Some(result) = rpc.result {
        Ok(result)
    } else {
        Err("No result".to_string())
    }
}

fn start_monerod_mining(rpc_url: &str, wallet_addr: &str, threads: u32) -> Result<(), String> {
    let params = serde_json::json!({
        "miner_address": wallet_addr,
        "threads_count": threads,
        "do_background_mining": false,
        "ignore_battery": true
    });
    monerod_rpc(rpc_url, "start_mining", params).map(|_| ())
}

fn stop_monerod_mining(rpc_url: &str) -> Result<(), String> {
    monerod_rpc(rpc_url, "stop_mining", serde_json::json!({})).map(|_| ())
}

fn query_mining_status(rpc_url: &str) -> Result<serde_json::Value, String> {
    monerod_rpc(rpc_url, "get_info", serde_json::json!({}))
}

fn find_xmrig() -> Option<String> {
    which::which("xmrig").ok().and_then(|p| p.into_os_string().into_string().ok())
}

fn spawn_xmrig(cmd: &str, args: &[&str]) -> Result<Child, String> {
    Command::new(cmd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())
}

fn monitor_xmrig(proc: &mut Child, pool_label: &str) {
    if let Some(out) = proc.stdout.take() {
        let reader = BufReader::new(out);
        let pool = pool_label.to_string();
        thread::spawn(move || {
            for line in reader.lines() {
                if let Ok(l) = line {
                    println!("[xmrig] {}", l);
                    let ll = l.to_lowercase();
                    if ll.contains("accepted") {
                        let ts = chrono::Local::now();
                        println!("[*] {}  SHARE ACCEPTED (pool={})", ts.format("%Y-%m-%d %H:%M:%S"), pool);
                    }
                }
            }
        });
    }
    if let Some(err) = proc.stderr.take() {
        let reader = BufReader::new(err);
        thread::spawn(move || {
            for line in reader.lines() {
                if let Ok(l) = line {
                    eprintln!("[xmrig err] {}", l);
                }
            }
        });
    }
}

fn main() {
    println!("=== miner controller (monero-focused) ===");
    let coin = prompt("Pilih coin (monero suggested) [monero/other]", Some("monero"));
    if coin.to_lowercase() != "monero" {
        println!("Catatan: sebagian besar coin modern (Polygon, Solana, dsb) menggunakan Proof-of-Stake atau token model — tidak bisa di-mine tradisional. Gunakan staking/validator/delegasi untuk coin PoS.");
        println!("Untuk Monero, lanjut.");
        // let user decide to continue anyway
        let cont = prompt("Tetap mau lanjut ke Monero? (y/n)", Some("y"));
        if cont.to_lowercase() != "y" { println!("Exit."); return; }
    }

    // interactive: wallet, solo or pool
    let mode = prompt("Mode (solo/pool)", Some("solo"));
    let wallet = prompt("Masukkan Monero wallet address", None);
    if wallet.is_empty() {
        println!("Wallet kosong. Exit.");
        return;
    }

    if mode.to_lowercase() == "solo" {
        let rpc_url = prompt("monerod RPC URL (full) (example: http://127.0.0.1:18081/json_rpc)", Some("http://127.0.0.1:18081/json_rpc"));
        let threads_in = prompt("Threads (0 = auto)", Some("0"));
        let threads: u32 = threads_in.parse().unwrap_or(0);
        println!("Mencoba start solo mining via monerod RPC: {}", rpc_url);
        match start_monerod_mining(&rpc_url, &wallet, threads) {
            Ok(()) => {
                println!("start_mining RPC dikirim. Memantau status tiap 10 detik. (Ctrl+C untuk stop dan exit)");
                loop {
                    match query_mining_status(&rpc_url) {
                        Ok(info) => {
                            // print some useful fields
                            let height = info.get("height").map(|v| v.to_string()).unwrap_or_default();
                            let mining = info.get("is_mining").map(|v| v.to_string()).unwrap_or_default();
                            let hashes = info.get("outgoing_connections").map(|v| v.to_string()).unwrap_or_default();
                            println!("=> height={} is_mining={} connections={}", height, mining, hashes);
                        }
                        Err(e) => {
                            eprintln!("RPC get_info error: {}", e);
                        }
                    }
                    thread::sleep(Duration::from_secs(10));
                }
            }
            Err(e) => {
                eprintln!("Gagal start mining: {}", e);
            }
        }
    } else {
        // pool mode: detect xmrig
        if let Some(xmrig_path) = find_xmrig() {
            println!("Ditemukan xmrig di: {}", xmrig_path);
            let pool_url = prompt("Masukkan pool URL (contoh: pool.minexmr.com:4444)", None);
            let pass = prompt("Password (biasanya x)", Some("x"));
            let worker = prompt("Worker name", Some("worker1"));
            let args = vec![
                "-o", &pool_url,
                "-u", &wallet,
                "-p", &pass,
                "-k", // keepalive
                "--user", &worker,
            ];
            // spawn
            match spawn_xmrig(&xmrig_path, &args.iter().map(|s| s.as_ref()).collect::<Vec<&str>>()) {
                Ok(mut child) => {
                    println!("xmrig started with pool {}", pool_url);
                    monitor_xmrig(&mut child, &pool_url);
                    match child.wait() {
                        Ok(status) => println!("xmrig exited: {:?}", status),
                        Err(e) => eprintln!("wait error: {}", e),
                    }
                }
                Err(e) => eprintln!("Gagal spawn xmrig: {}", e),
            }
        } else {
            eprintln!("xmrig tidak ditemukan di PATH. Install xmrig atau gunakan mode solo dengan monerod RPC.");
        }
    }
}
