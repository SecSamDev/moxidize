use std::{cell::RefCell, io::{Read, Write}, path::PathBuf};

use moxidize_core::err::{MoxidizeError, MoxidizeResult};
use reqwest::Certificate;

use crate::state::{SERVER_ADDRESS, SERVER_PORT};


pub const SERVER_CERTIFICATE : &[u8] = include_bytes!(env!("CA_CERT"));

thread_local! {
    pub static CLIENT: RefCell<reqwest::blocking::Client> = RefCell::new(instance_client().unwrap());
}

fn instance_client() -> MoxidizeResult<reqwest::blocking::Client> {
    let agent = reqwest::blocking::ClientBuilder::new().user_agent("moxidize-agent/1.0.0").https_only(true).use_rustls_tls().add_root_certificate(Certificate::from_pem(SERVER_CERTIFICATE).map_err(|e| MoxidizeError::Other(format!("Invalid pem for ca.crt: {}", e)))?);
    agent.build().map_err(|e| MoxidizeError::Other(e.to_string()))
}

pub fn download_file(file_name : &str) -> MoxidizeResult<PathBuf> {
    let token = crate::auth::load_agent_token()?;
    download_file_with_auth(file_name, &token)
}

fn download_file_with_auth(file_name : &str, token: &str) -> MoxidizeResult<PathBuf> {
    let destination = std::env::current_dir().unwrap_or_default().join(file_name);
    let file_url = format!("https://{}:{}/_agent/file/{}", SERVER_ADDRESS, SERVER_PORT, file_name);
    let res = CLIENT.with_borrow(|v| {
        v.get(&file_url)
            .header("Authorization", format!("Bearer {}", token))
            .send()
    }).map_err(|e| MoxidizeError::Other(format!("Error getting file {}: {}", file_name, e)))?;
    let mut res = match res.error_for_status() {
        Ok(v) => v,
        Err(e) => return Err(MoxidizeError::Other(format!("Error getting file {}: {}", file_name, e)))
    };
    let mut file = std::fs::File::create(&destination).map_err(|e| MoxidizeError::Other(format!("Cannot create file {}: {}", destination.to_str().unwrap_or_default(), e)))?;
    let mut buffer = vec![0; 1024];
    loop {
        let readed = res.read(&mut buffer).map_err(|e| MoxidizeError::Other(format!("Cannot read download file response: {}", e)))?;
        if readed == 0 {
            break
        }
        file.write(&buffer[0..readed]).map_err(|e| MoxidizeError::Other(format!("Cannot write to downloaded file: {}", e)))?;
    }
    Ok(destination)
}

pub fn upload_file(file_name : &str, location : PathBuf) -> MoxidizeResult<()> {
    let token = crate::auth::load_agent_token()?;
    upload_file_with_auth(file_name, location, &token)
}

fn upload_file_with_auth(file_name : &str, location : PathBuf, token: &str) -> MoxidizeResult<()> {
    let file_url = format!("https://{}:{}/_agent/file/{}", SERVER_ADDRESS, SERVER_PORT, file_name);
    let mut file = std::fs::File::open(&location).map_err(|e| MoxidizeError::Other(format!("Cannot open file {}: {}", location.to_str().unwrap_or_default(), e)))?;
    let mut buffer = Vec::with_capacity(100_000);
    file.read_to_end(&mut buffer).map_err(|e| MoxidizeError::Other(format!("Cannot read file {}: {}", location.to_str().unwrap_or_default(), e)))?;
    let res = CLIENT.with_borrow(|v| {
        v.post(&file_url)
            .header("Authorization", format!("Bearer {}", token))
            .body(buffer)
            .send()
    }).map_err(|e| MoxidizeError::Other(format!("Error uploading file {}: {}", file_name, e)))?;
    let _res = match res.error_for_status() {
        Ok(v) => v,
        Err(e) => return Err(MoxidizeError::Other(format!("Error uploading file {}: {}", file_name, e)))
    };
    Ok(())
}