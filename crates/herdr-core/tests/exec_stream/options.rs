//! The subset of libtest's command line used to select and run these tests.

pub struct Options {
    filters: Vec<String>,
    exact: bool,
    pub list: bool,
}

impl Options {
    pub fn matches(&self, name: &str) -> bool {
        self.filters.is_empty()
            || self.filters.iter().any(|filter| if self.exact { name == filter } else { name.contains(filter) })
    }
}

pub fn parse(args: impl IntoIterator<Item = impl Into<String>>) -> Result<Options, String> {
    let mut args = args.into_iter().map(Into::into);
    let mut options = Options { filters: Vec::new(), exact: false, list: false };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--exact" => options.exact = true,
            "--nocapture" => {} // This harness always prints output and runs tests serially.
            "--list" => options.list = true,
            "--test-threads" => {
                let value = args.next().ok_or("--test-threads requires a positive integer")?;
                threads(&value)?;
            }
            _ if arg.starts_with("--test-threads=") => threads(&arg["--test-threads=".len()..])?,
            _ if arg.starts_with('-') => return Err(format!("unrecognized option: {arg}")),
            _ => options.filters.push(arg),
        }
    }
    Ok(options)
}

fn threads(value: &str) -> Result<(), String> {
    match value.parse::<usize>() {
        Ok(n) if n > 0 => Ok(()),
        _ => Err("--test-threads requires a positive integer".into()),
    }
}
