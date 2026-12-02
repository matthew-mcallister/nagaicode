use std::io::Write;
use std::sync::OnceLock;

use env_logger::Env;

use crate::config::Dirs;

#[cfg(not(test))]
use self::real::log_target;
#[cfg(test)]
use self::mock::log_target;

static INIT: OnceLock<()> = OnceLock::new();

pub fn init_logging(dirs: &Dirs) {
    INIT.get_or_init(|| {
        let target = match log_target(dirs) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("warning: failed to initialize logging: {e}");
                return;
            }
        };
        env_logger::Builder::from_env(Env::default())
            .target(target)
            .format(|buf, record| {
                writeln!(
                    buf,
                    "[{} {}] {}",
                    record.level(),
                    record.target(),
                    record.args(),
                )
            })
            .init();
    });
}

#[cfg(not(test))]
mod real {
    use std::path::Path;

    use chrono::Local;
    use env_logger::Target;

    use crate::config::Dirs;
    use crate::error::AnyResult;

    // FIXME: this should be state_dir() not data_dir()
    fn log_file_path(dirs: &Dirs) -> AnyResult<String> {
        let mut dir = dirs.data().to_path_buf();
        dir.push("log");
        std::fs::create_dir_all(&dir)?;
        let timestamp = Local::now().format("%Y-%m-%dT%H%M%S");
        let prefix = (|| -> Option<String> {
            let path = std::env::args().next()?;
            Some(Path::new(&path).file_stem()?.to_str()?.to_owned())
        })().unwrap_or("nagai".to_owned());
        let path = dir.join(format!("{prefix}-{timestamp}.log"));
        Ok(path.to_str().unwrap().to_string())
    }

    /// Logs to a timestamped log file
    pub(super) fn log_target(dirs: &Dirs) -> AnyResult<Target> {
        let path = log_file_path(dirs)?;
        Ok(Target::Pipe(Box::new(std::fs::File::create(&path)?)))
    }
}

#[cfg(test)]
mod mock {
    use env_logger::Target;
    
    use crate::config::Dirs;
    use crate::error::AnyResult;

    /// Logs to stdout
    pub(super) fn log_target(_dirs: &Dirs) -> AnyResult<Target> {
        Ok(Target::Stdout)
    }
}