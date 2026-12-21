#!/usr/bin/env -S uv run --script
#
# /// script
# requires-python = ">=3.12"
# dependencies = [
#     "okf-parser",
# ]
#
# [tool.uv.sources]
# okf-parser = { path = "..", editable = true }
# ///
"""Compare single-call vs batch Rust Markdown facts extraction."""

from __future__ import annotations

import argparse
import json
import statistics
import time
from pathlib import Path
from typing import TYPE_CHECKING

from okf_parser.rust_core import rust_markdown_facts_batch

if TYPE_CHECKING:
    from collections.abc import Callable


def elapsed_ns(operation: Callable[[], object]) -> int:
    """Measure one operation with the monotonic high-resolution clock."""
    start = time.perf_counter_ns()
    operation()
    return time.perf_counter_ns() - start


def main() -> None:
    """Measure per-document subprocess calls vs a single batched Rust facts call."""
    parser = argparse.ArgumentParser()
    parser.add_argument("--documents", type=int, default=10_000)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--rust-core", type=Path, required=True)
    args = parser.parse_args()
    if args.documents < 1:
        parser.error("--documents must be at least 1")
    if args.rounds < 1:
        parser.error("--rounds must be at least 1")
    if not args.rust_core.is_file():
        parser.error(f"--rust-core path does not exist: {args.rust_core}")
    bodies = [
        f"# Concept {index}\n\n"
        + "\n\n".join(
            f"Paragraph {part} with [next](concept-{(index + 1) % args.documents}.md)."
            for part in range(4)
        )
        + "\n"
        for index in range(args.documents)
    ]

    single = [rust_markdown_facts_batch((body,), args.rust_core)[0] for body in bodies]
    batch = rust_markdown_facts_batch(bodies, args.rust_core)
    if single != list(batch):
        msg = "single-call and batch Rust facts differ"
        raise SystemExit(msg)

    single_ns = statistics.median(
        elapsed_ns(
            lambda: [rust_markdown_facts_batch((body,), args.rust_core)[0] for body in bodies]
        )
        for _ in range(args.rounds)
    )
    batch_ns = statistics.median(
        elapsed_ns(lambda: rust_markdown_facts_batch(bodies, args.rust_core))
        for _ in range(args.rounds)
    )
    print(  # noqa: T201
        json.dumps(
            {
                "mode": "single_call_vs_batch",
                "rust_core": str(args.rust_core),
                "documents": args.documents,
                "rounds": args.rounds,
                "single_call_ms": single_ns // 1_000_000,
                "rust_batch_ms": batch_ns // 1_000_000,
                "single_call_ns_per_document": single_ns // args.documents,
                "rust_batch_ns_per_document": batch_ns // args.documents,
                "batch_speedup": single_ns / batch_ns,
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
