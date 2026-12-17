//! yuheng-drone —— 无人机交付链领域插件（内核通过 `yuheng-*.exe` 约定加载）。

mod chainrun;
mod cli;
mod fw;
mod registry;
mod sim;
mod tools;

pub use yuheng_daemon::{audit, error, fsutil, json, py, spec};

fn main() {
    let code = cli::run();
    std::process::exit(code);
}
