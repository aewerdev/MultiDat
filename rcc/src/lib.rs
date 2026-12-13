//! RCC — Robustly Compactized C.
//!
//! Однопроходный компилятор подмножества C (с `string`, `vector`, `cmath`,
//! `cout`/`cin` из C++) прямо в машинный код Xtensa LX6. Работает без кучи:
//! вся память — в [`Workspace`] фиксированного размера, код пишется через
//! [`CodeSink`] (на плате — сразу в IRAM слота).
//!
//! «Robustly»: в языке нет указателей; индексы массивов, `vector` и `string`
//! проверяются, деление на ноль и переполнение стека ловятся — ошибка
//! программы завершает только её процесс с понятным сообщением и номером строки.

#![cfg_attr(not(feature = "std"), no_std)]

pub mod abi;
mod cg;
mod lex;
pub mod rt;
#[cfg(feature = "std")]
pub mod emu;
mod xt;

pub use cg::{compile, CodeSink, CompileError, Output, Target, Workspace};
