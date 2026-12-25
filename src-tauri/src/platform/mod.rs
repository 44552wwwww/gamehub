//! 与操作系统边界相关的“平台”能力。
//!
//! T11 只在这里提供只读卸载计划与注入式执行器：
//! - 不读取 Windows 注册表；
//! - 不启动真实卸载器；
//! - 所有删除只经过 [`uninstall::FileOps`]，由调用方注入；
//! - 计划阶段只做读取（`metadata` / `read_dir`），不创建、不写入、不删除。

pub mod uninstall;

pub use uninstall::*;
