//! One SSH process per operation. Avoid printing server-controlled messages,
//! SSH diagnostics or URLs, which may contain credentials.
use super::protocol::{Advertisement, IO, ZERO, flush, packet, send};
use crate::{
    Error, Result, graph,
    object::{ObjectId, ObjectKind},
    pack,
    repo::Repository,
};
use std::{
    collections::{BTreeSet, HashSet},
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdout, Command, Stdio},
};

const UNKNOWN: Error = Error::Remote("push outcome unknown; fetch before retrying");
const REJECTED: Error = Error::Remote("push rejected by server");
const INVALID_URL: Error = Error::Remote("expected ssh://host/absolute/path without credentials");

pub(super) enum Service {
    Upload,
    Receive,
}

pub(super) struct Session {
    child: Child,
    reader: BufReader<ChildStdout>,
    pub ad: Advertisement,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Also covers malformed responses while the server is waiting for input.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Session {
    pub fn open(url: &str, service: Service) -> Result<Self> {
        let (host, path) = url
            .strip_prefix("ssh://")
            .and_then(|s| s.split_once('/'))
            .ok_or(INVALID_URL)?;
        if host.is_empty()
            || host.starts_with('-')
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || path.is_empty()
            || path.chars().any(char::is_control)
            || path.contains(['"', '\\', '?', '#', '%'])
        {
            return Err(INVALID_URL);
        }
        let program = match service {
            Service::Upload => "git-upload-pack",
            Service::Receive => "git-receive-pack",
        };
        // OpenSSH forwards the command to a remote shell as a single string.
        let quoted = path.replace('\'', "'\\''");
        let mut child = Command::new("ssh")
            .args([
                "-T",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "--",
                host,
            ])
            .arg(format!("{program} '/{quoted}'"))
            .env_remove("GIT_PROTOCOL")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Remote("cannot start ssh"))?;
        let reader = BufReader::new(child.stdout.take().ok_or(IO)?);
        let mut session = Self {
            child,
            reader,
            ad: Advertisement::default(),
        };
        session.ad = Advertisement::read(&mut session.reader)?;
        Ok(session)
    }

    fn finish(&mut self) -> Result<()> {
        self.child.stdin.take();
        if self.reader.read(&mut [0]).map_err(|_| IO)? != 0
            || !self.child.wait().map_err(|_| IO)?.success()
        {
            return Err(IO);
        }
        Ok(())
    }

    pub fn download(&mut self, repo: &Repository, roots: &[ObjectId]) -> Result<()> {
        let mut wants = BTreeSet::new();
        for id in roots {
            repo.check_object_path(id)?;
            match repo.read_object(id) {
                Ok(_) => {}
                Err(Error::ObjectNotFound(_)) => {
                    wants.insert(*id);
                }
                Err(e) => return Err(e),
            }
        }
        let out = self.child.stdin.as_mut().ok_or(IO)?;
        if wants.is_empty() {
            flush(out)?;
            return self.finish();
        }
        let mut caps = String::new();
        for cap in ["ofs-delta", "no-progress"] {
            if self.ad.caps.contains(cap) {
                caps.push(' ');
                caps.push_str(cap);
            }
        }
        for id in wants {
            send(out, &format!("want {id}{caps}"))?;
            caps.clear();
        }
        flush(out)?;
        // Single-ACK mode: one batch of haves followed directly by done.
        let mut haves = BTreeSet::new();
        for (name, id) in repo.list_refs("refs")? {
            if !name.starts_with("refs/heads/") && !name.starts_with("refs/remotes/") {
                continue;
            }
            repo.check_object_path(&id)?;
            if repo.read_object(&id)?.kind == ObjectKind::Commit {
                haves.insert(id);
            }
        }
        for id in &haves {
            send(out, &format!("have {id}"))?;
        }
        send(out, "done")?;
        self.child.stdin.take();
        // A common "have" may be acknowledged immediately and again on
        // "done". A raw PACK header cannot start with a hex digit.
        for _ in 0..2 {
            let response = packet(&mut self.reader)?.ok_or(IO)?;
            if response == "NAK" {
                break;
            }
            if !response
                .strip_prefix("ACK ")
                .and_then(|s| s.parse::<ObjectId>().ok())
                .is_some_and(|id| haves.contains(&id))
            {
                return Err(Error::Remote("unexpected negotiation response"));
            }
            if self.reader.fill_buf().map_err(|_| IO)?.starts_with(b"P") {
                break;
            }
        }
        let mut bytes = Vec::new();
        self.reader
            .by_ref()
            .take(pack::LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| IO)?;
        if bytes.len() > pack::LIMIT {
            return Err(Error::Pack("incoming pack too large"));
        }
        self.finish()?;
        pack::unpack(repo, &bytes)
    }

    pub fn push(
        &mut self,
        repo: &Repository,
        name: &str,
        old: Option<ObjectId>,
        tip: ObjectId,
    ) -> Result<()> {
        let out = self.child.stdin.as_mut().ok_or(IO)?;
        if old == Some(tip) {
            flush(out)?;
            return self.finish();
        }
        if !self.ad.caps.contains("report-status") {
            return Err(Error::Unsupported("push without report-status"));
        }
        // A newly created branch can point to a commit already advertised
        // under another name. The server still expects an empty pack.
        let base = if self.ad.refs.values().any(|id| *id == tip) {
            Some(tip)
        } else {
            old
        };
        let known: HashSet<_> = graph::reachable(repo, base)?.into_iter().collect();
        let mut ids = graph::reachable(repo, [tip])?;
        ids.retain(|id| !known.contains(id));
        let deltas = self.ad.caps.contains("ofs-delta");
        let bytes = pack::write::wire_pack(repo, &ids, deltas)?;
        let old = old.unwrap_or(ZERO);
        send(out, &format!("{old} {tip} {name}\0report-status"))?;
        flush(out).map_err(|_| UNKNOWN)?;
        out.write_all(&bytes).map_err(|_| UNKNOWN)?;
        self.child.stdin.take();

        let mut status = || {
            packet(&mut self.reader)
                .map_err(|_| UNKNOWN)?
                .ok_or(UNKNOWN)
        };
        let unpack = status()?;
        if unpack != "unpack ok" {
            return Err(if unpack.starts_with("unpack ") {
                REJECTED
            } else {
                UNKNOWN
            });
        }
        let result = status()?;
        if result.starts_with(&format!("ng {name} ")) {
            return Err(REJECTED);
        }
        if result != format!("ok {name}")
            || packet(&mut self.reader).map_err(|_| UNKNOWN)?.is_some()
        {
            return Err(UNKNOWN);
        }
        self.finish().map_err(|_| UNKNOWN)
    }
}
