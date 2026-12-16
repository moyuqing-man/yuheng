//! 通用内核层：只放「内核与插件都要用」的最小能力，不含任何领域知识。
//!
//! - `json` / `error` / `fsutil` / `audit`：基础设施；
//! - `spec`：工具描述结构，内核注册表与插件 `describe` 共用同一套字段；
//! - `py`：Python 进程桥（只起进程、收 JSON，不重写任何脚本）；
//! - `sandbox`：项目沙箱（文件囚笼 / 命令隔离 / 网络策略 / 二进制模拟入口）。

pub mod audit;
pub mod asset;
pub mod assembly;
pub mod assembly_solver;
pub mod adv;
pub mod adv3;
pub mod shell;
pub mod env;
pub mod annotate;
pub mod error;
pub mod fea;
pub mod fsutil;
pub mod json;
pub mod legacy;
pub mod glb;
pub mod lab;
pub mod multibody;
pub mod notify;
pub mod opinion;
pub mod pack;
pub mod py;
pub mod rules;
pub mod sandbox;
pub mod security;
pub mod skill;
pub mod spec;
