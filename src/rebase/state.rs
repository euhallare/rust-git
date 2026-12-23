//! One checksummed checkpoint, independent of Git's rebase directories.
//! Record the intended commit before moving HEAD so retries can tell if
//! the ref update succeeded even when the next checkpoint was interrupted.
use super::*;
use std::fmt::Write;

pub(super) struct State {
    pub branch: String,
    pub original: ObjectId,
    pub onto: ObjectId,
    pub tip: ObjectId,
    pub steps: Vec<Step>,
    pub cursor: usize,
    pub conflict: bool,
    pub writing: Option<ObjectId>,
}
const BAD: Error = Error::Rebase("invalid rebase checkpoint");
impl State {
    pub fn save(&self, repo: &Repository) -> Result<()> {
        let mut body = format!(
            "{}\n{} {} {} {} {} {}\n",
            self.branch,
            self.original,
            self.onto,
            self.tip,
            self.cursor,
            self.conflict,
            self.writing.unwrap_or_else(reflog::zero)
        );
        for (action, id) in &self.steps {
            writeln!(body, "{} {id}", action.name()).map_err(|_| BAD)?;
        }
        let sum = object::hash_object(ObjectKind::Blob, body.as_bytes());
        write_locked(
            &repo.git_dir().join(STATE),
            format!("{sum}\n{body}").as_bytes(),
        )
    }

    pub fn load(repo: &Repository) -> Result<Self> {
        let text = read_file(&repo.git_dir().join(STATE))?;
        let (sum, body) = text.split_once('\n').ok_or(BAD)?;
        if object::hash_object(ObjectKind::Blob, body.as_bytes()).to_hex() != sum {
            return Err(BAD);
        }
        let mut lines = body.lines();
        let branch = checkout::branch_ref(
            lines
                .next()
                .and_then(|s| s.strip_prefix("refs/heads/"))
                .ok_or(BAD)?,
        )?;
        let fields = lines
            .next()
            .ok_or(BAD)?
            .split_whitespace()
            .collect::<Vec<_>>();
        let [original, onto, tip, cursor, conflict, writing] = fields.as_slice() else {
            return Err(BAD);
        };
        let mut steps = Vec::new();
        for line in lines {
            let (action, id) = line.split_once(' ').ok_or(BAD)?;
            steps.push((Action::parse(action)?, id.parse()?));
        }
        let writing = writing.parse::<ObjectId>()?;
        let state = Self {
            branch,
            original: original.parse()?,
            onto: onto.parse()?,
            tip: tip.parse()?,
            cursor: cursor.parse().map_err(|_| BAD)?,
            conflict: conflict.parse().map_err(|_| BAD)?,
            writing: (writing != reflog::zero()).then_some(writing),
            steps,
        };
        if state.cursor > state.steps.len()
            || ((state.conflict || state.writing.is_some()) && state.cursor == state.steps.len())
        {
            return Err(BAD);
        }
        Ok(state)
    }

    pub fn check_branch(&self, repo: &Repository) -> Result<()> {
        if repo.resolve_ref(&self.branch)? != Some(self.original) {
            return Err(Error::Rebase("original branch moved during replay"));
        }
        Ok(())
    }

    pub fn advance(&mut self, repo: &Repository, id: ObjectId) -> Result<()> {
        self.cursor += 1;
        self.tip = id;
        self.writing = None;
        self.conflict = false;
        self.save(repo)?;
        clear_marker(repo)
    }
}
