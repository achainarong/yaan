use std::io;

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
pub use supported::start;

#[cfg(not(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "aarch64", target_arch = "x86_64")
)))]
pub fn start() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Profiling is unavailable on this platform",
    ))
}

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
mod supported {
    use super::io;
    use std::{io::Write, thread, time::Duration};

    use flate2::{Compression, write::GzEncoder};
    use mimalloc_pprof::{MiMalloc, prof};
    use pprof::protos::Message;
    use tiny_http::{Header, Method, Request, Response, Server};

    #[global_allocator]
    static ALLOCATOR: MiMalloc = MiMalloc;

    pub fn start() -> io::Result<()> {
        let server = Server::http("127.0.0.1:6060").map_err(|error| {
            io::Error::other(format!("Cannot start profiler on 127.0.0.1:6060: {error}"))
        })?;
        if !prof::start(64 * 1024) {
            return Err(io::Error::other("Cannot start sampled heap profiling"));
        }
        let worker = thread::Builder::new()
            .name("yaan-profiler".into())
            .spawn(move || {
                for request in server.incoming_requests() {
                    respond(request);
                }
            });
        if worker.is_err() {
            prof::stop();
        }
        worker?;
        Ok(())
    }

    fn respond(request: Request) {
        let (path, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
        let (status, body) = match (request.method(), path) {
            (&Method::Get, "/debug/pprof" | "/debug/pprof/") => (
                200,
                b"CPU profile: /debug/pprof/profile?seconds=30\nHeap profile: /debug/pprof/heap\n"
                    .to_vec(),
            ),
            (&Method::Get, "/debug/pprof/heap") => match heap() {
                Ok(data) => return respond_profile(request, data),
                Err(error) => (500, error.to_string().into_bytes()),
            },
            (&Method::Get, "/debug/pprof/profile") => {
                let seconds = query
                    .split('&')
                    .find_map(|param| param.strip_prefix("seconds="));
                match seconds.unwrap_or("30").parse::<u64>() {
                    Ok(seconds @ 1..=60) => match cpu(seconds) {
                        Ok(data) => return respond_profile(request, data),
                        Err(error) => (500, error.to_string().into_bytes()),
                    },
                    _ => (400, b"seconds must be between 1 and 60\n".to_vec()),
                }
            }
            (&Method::Get, _) => (404, b"Profile not available\n".to_vec()),
            _ => (405, b"Use GET\n".to_vec()),
        };
        let _ = request.respond(Response::from_data(body).with_status_code(status));
    }

    fn respond_profile(request: Request, data: Vec<u8>) {
        let header = Header::from_bytes("Content-Type", "application/octet-stream")
            .expect("static content-type");
        let _ = request.respond(Response::from_data(data).with_header(header));
    }

    fn cpu(seconds: u64) -> io::Result<Vec<u8>> {
        let guard = pprof::ProfilerGuard::new(99).map_err(io::Error::other)?;
        thread::sleep(Duration::from_secs(seconds));
        let report = guard.report().build().map_err(io::Error::other)?;
        drop(guard);
        let profile = report.pprof().map_err(io::Error::other)?;
        compressed(&profile.encode_to_vec())
    }

    fn heap() -> io::Result<Vec<u8>> {
        let data = prof::dump_proto_to_vec();
        if data.is_empty() {
            return Err(io::Error::other("Could not capture a heap profile"));
        }
        compressed(&data)
    }

    fn compressed(data: &[u8]) -> io::Result<Vec<u8>> {
        let mut output = GzEncoder::new(Vec::new(), Compression::default());
        output.write_all(data)?;
        output.finish()
    }
}
