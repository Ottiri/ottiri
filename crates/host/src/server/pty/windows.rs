use super::super::orphans::Group;
use super::{Ends, Running};
use ottiri_platform::console::{Console, Program, Start};
use ottiri_platform::job::Job;
use portable_pty::CommandBuilder;
use std::fs::File;
use std::io;
use std::sync::Arc;

/// Programs hear of the end when their console closes, and its output ends only then.
pub(in super::super) const CLOSING_HANGS_UP: bool = true;

/// The input of the console.
pub(in super::super) type Direct = File;

pub(in super::super) use ottiri_platform::console::write_now;

pub(in super::super) struct Child(Program);

impl Child {
    pub fn id(&self) -> Option<u32> {
        Some(self.0.id())
    }

    pub fn wait(&mut self) -> io::Result<i32> {
        self.0.wait()
    }
}

pub(in super::super) struct Master {
    // Before the console: closing that waits as long as somebody could still read its output.
    ends: Option<(File, File)>,
    console: Console,
    #[cfg(test)]
    size: std::cell::Cell<(u16, u16)>,
}

impl Master {
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        #[cfg(test)]
        self.size.set((cols, rows));
        self.console.resize(cols, rows).map_err(|e| e.to_string())
    }

    #[cfg(test)]
    pub fn size(&self) -> (u16, u16) {
        self.size.get()
    }

    /// There are no jobs in the foreground: one Job holds everything.
    pub fn foreground(&self) -> Option<Group> {
        None
    }

    /// Both directions, once.
    pub fn ends(&mut self) -> Result<Ends, String> {
        let (input, output) = self.ends.take().ok_or("the console is in use")?;
        Ok(Ends {
            direct: input.try_clone().ok(),
            reader: Box::new(output),
            writer: Box::new(input),
        })
    }
}

/// Start `command` in a console and a Job of its own.
pub(in super::super) fn start(
    command: CommandBuilder,
    (cols, rows): (u16, u16),
) -> Result<Running, String> {
    let opened = Console::open(cols, rows);
    let (console, input, output) = opened.map_err(|e| format!("failed to open a console: {e}"))?;
    let master = Master {
        ends: Some((input, output)),
        console,
        #[cfg(test)]
        size: (cols, rows).into(),
    };
    let job = Job::new().map_err(|e| format!("failed to make a Job: {e}"))?;
    let line = command.get_argv();
    let environment: Vec<_> = command
        .iter_full_env_as_str()
        .map(|(name, value)| (name.into(), value.into()))
        .collect();
    let start = Start {
        line,
        folder: command.get_cwd().map(|it| it.as_os_str()),
        environment: &environment,
    };
    let program = master.console.start(&job, &start).map_err(|e| {
        let name = line.first().cloned().unwrap_or_default();
        format!("failed to start {}: {e}", name.display())
    })?;
    Ok(Running {
        child: Child(program),
        master,
        group: Some(Arc::new(job)),
    })
}
