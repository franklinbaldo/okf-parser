# /// script
# requires-python = ">=3.12"
# dependencies = [
#   "okf-parser>=0.45.4,<0.46",
# ]
# ///
# ruff: noqa: T201
"""Project Python source into a deterministic, disposable OKF bundle."""

from __future__ import annotations

import argparse
import ast
import hashlib
import json
import re
import shutil
import sys
import tempfile
from contextlib import contextmanager
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING, NoReturn

from codebase_okf_contract import GENERATED_BY, ResolutionStatus

from okf_parser import validate_path

if TYPE_CHECKING:
    from collections.abc import Iterator

DEFAULT_IGNORED_DIRS = frozenset(
    {
        ".git",
        ".mypy_cache",
        ".pytest_cache",
        ".ruff_cache",
        ".tox",
        ".venv",
        "__pycache__",
        "build",
        "dist",
        "node_modules",
        "venv",
    }
)


class ScopeKind(StrEnum):
    """Lexical scope kinds tracked during AST traversal."""

    CLASS = "class"
    FUNCTION = "function"


@dataclass(frozen=True)
class ScopeFrame:
    """One active lexical scope frame on the AST visitor stack."""

    kind: ScopeKind
    name: str
    line_start: int
    col_offset: int


@dataclass(frozen=True)
class Parameter:
    """One Python function parameter observed in source syntax."""

    name: str
    kind: str
    annotation: str
    default: str

    def render(self) -> str:
        """Render a compact deterministic signature fragment."""
        text = self.name
        if self.annotation:
            text += f": {self.annotation}"
        if self.default:
            text += f" = {self.default}"
        return text


@dataclass(frozen=True)
class Field:
    """One class-level field assignment observed in source syntax."""

    name: str
    annotation: str
    default: str
    line: int


@dataclass(frozen=True)
class CallObservation:
    """One syntactic call expression attributed to its lexical callable."""

    expression: str
    callee: str
    line_start: int
    line_end: int
    col_offset: int


@dataclass(frozen=True)
class Symbol:
    """A source symbol plus syntax-level metadata useful to an agent."""

    concept_type: str
    kind: str
    name: str
    qualname: str
    line_start: int
    col_offset: int
    line_end: int
    parent_qualname: str | None
    parent_line_start: int | None
    parent_col_offset: int | None
    signature: str
    parameters: tuple[Parameter, ...]
    return_annotation: str
    docstring: str
    decorators: tuple[str, ...]
    bases: tuple[str, ...]
    fields: tuple[Field, ...]
    calls: tuple[CallObservation, ...]


@dataclass(frozen=True)
class ImportRecord:
    """One import statement preserved as source-level evidence."""

    targets: tuple[str, ...]
    line_start: int
    line_end: int
    col_offset: int


@dataclass(frozen=True)
class ModuleRecord:
    """All syntax facts extracted from one Python module."""

    source_path: str
    module_name: str
    docstring: str
    symbols: tuple[Symbol, ...]
    imports: tuple[ImportRecord, ...]


def _unparse(node: ast.AST | None) -> str:
    """Return deterministic source-like text for an AST node."""
    return ast.unparse(node) if node is not None else ""


def _decorators(
    node: ast.ClassDef | ast.FunctionDef | ast.AsyncFunctionDef,
) -> tuple[str, ...]:
    """Return source-like decorator expressions without leading at signs."""
    return tuple(_unparse(item) for item in node.decorator_list)


def _parameters(
    node: ast.FunctionDef | ast.AsyncFunctionDef,
) -> tuple[Parameter, ...]:
    """Normalize Python's argument model into ordered parameter records."""
    args = node.args
    positional = [*args.posonlyargs, *args.args]
    defaults_offset = len(positional) - len(args.defaults)
    parameters: list[Parameter] = []

    for index, item in enumerate(positional):
        default = (
            _unparse(args.defaults[index - defaults_offset]) if index >= defaults_offset else ""
        )
        kind = "positional_only" if index < len(args.posonlyargs) else "positional_or_keyword"
        parameters.append(Parameter(item.arg, kind, _unparse(item.annotation), default))

    if args.vararg is not None:
        parameters.append(
            Parameter(
                f"*{args.vararg.arg}",
                "var_positional",
                _unparse(args.vararg.annotation),
                "",
            )
        )

    for item, default_node in zip(args.kwonlyargs, args.kw_defaults, strict=True):
        parameters.append(
            Parameter(
                item.arg,
                "keyword_only",
                _unparse(item.annotation),
                _unparse(default_node),
            )
        )

    if args.kwarg is not None:
        parameters.append(
            Parameter(
                f"**{args.kwarg.arg}",
                "var_keyword",
                _unparse(args.kwarg.annotation),
                "",
            )
        )

    return tuple(parameters)


def _signature(
    node: ast.FunctionDef | ast.AsyncFunctionDef,
    parameters: tuple[Parameter, ...],
    return_annotation: str,
) -> str:
    """Render a compact semantic signature without embedding the function body."""
    parts: list[str] = []
    posonly_count = sum(item.kind == "positional_only" for item in parameters)
    has_vararg = any(item.kind == "var_positional" for item in parameters)
    keyword_only_started = False

    for index, item in enumerate(parameters):
        if item.kind == "keyword_only" and not has_vararg and not keyword_only_started:
            parts.append("*")
            keyword_only_started = True
        parts.append(item.render())
        if posonly_count and index + 1 == posonly_count:
            parts.append("/")

    prefix = "async def" if isinstance(node, ast.AsyncFunctionDef) else "def"
    signature = f"{prefix} {node.name}({', '.join(parts)})"
    if return_annotation:
        signature += f" -> {return_annotation}"
    return signature


def _class_fields(node: ast.ClassDef) -> tuple[Field, ...]:
    """Collect direct class-body assignments without descending into methods."""
    fields: list[Field] = []
    for item in node.body:
        if isinstance(item, ast.AnnAssign) and isinstance(item.target, ast.Name):
            fields.append(
                Field(
                    item.target.id,
                    _unparse(item.annotation),
                    _unparse(item.value),
                    item.lineno,
                )
            )
        elif isinstance(item, ast.Assign):
            value = _unparse(item.value)
            fields.extend(
                Field(target.id, "", value, item.lineno)
                for target in item.targets
                if isinstance(target, ast.Name)
            )
    return tuple(fields)


class CallCollector(ast.NodeVisitor):
    """Collect calls without attributing nested definition bodies to their parent."""

    def __init__(self) -> None:
        """Initialize an empty call observation accumulator."""
        self.calls: list[CallObservation] = []

    def visit_Call(self, node: ast.Call) -> None:
        """Record the call expression and continue through its arguments/value."""
        expression = _unparse(node.func)
        if isinstance(node.func, ast.Name):
            callee = node.func.id
        elif isinstance(node.func, ast.Attribute):
            callee = node.func.attr
        else:
            callee = expression
        self.calls.append(
            CallObservation(
                expression=expression,
                callee=callee,
                line_start=node.lineno,
                line_end=node.end_lineno or node.lineno,
                col_offset=node.col_offset,
            )
        )
        self.generic_visit(node)

    def _visit_nested_function_header(
        self,
        node: ast.FunctionDef | ast.AsyncFunctionDef,
    ) -> None:
        """Visit enclosing-scope decorators and defaults while skipping the nested body."""
        for decorator in node.decorator_list:
            self.visit(decorator)
        for default in node.args.defaults:
            self.visit(default)
        for kw_default in node.args.kw_defaults:
            if kw_default is not None:
                self.visit(kw_default)

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        """Visit nested function decorators and defaults without descending into its body."""
        self._visit_nested_function_header(node)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        """Visit nested async function decorators and defaults without entering its body."""
        self._visit_nested_function_header(node)

    def visit_ClassDef(self, node: ast.ClassDef) -> None:
        """Visit nested class decorators, bases, and keywords without entering its body."""
        for decorator in node.decorator_list:
            self.visit(decorator)
        for base in node.bases:
            self.visit(base)
        for keyword in node.keywords:
            self.visit(keyword.value)


def _calls(
    node: ast.FunctionDef | ast.AsyncFunctionDef,
) -> tuple[CallObservation, ...]:
    """Collect calls directly attributable to a function's executable body."""
    collector = CallCollector()
    for statement in node.body:
        collector.visit(statement)
    return tuple(collector.calls)


class PythonFacts(ast.NodeVisitor):
    """Extract syntax-grounded code facts while preserving lexical provenance."""

    def __init__(self) -> None:
        """Initialize lexical scope and extracted fact accumulators."""
        self._scope: list[ScopeFrame] = []
        self.symbols: list[Symbol] = []
        self.imports: list[ImportRecord] = []

    @contextmanager
    def _enter_scope(
        self, kind: ScopeKind, name: str, line_start: int, col_offset: int
    ) -> Iterator[None]:
        self._scope.append(
            ScopeFrame(kind=kind, name=name, line_start=line_start, col_offset=col_offset)
        )
        try:
            yield
        finally:
            self._scope.pop()

    def _qualname(self, name: str) -> str:
        return ".".join([*(frame.name for frame in self._scope), name])

    def _parent_qualname(self) -> str | None:
        return ".".join(frame.name for frame in self._scope) if self._scope else None

    def _parent_line_start(self) -> int | None:
        return self._scope[-1].line_start if self._scope else None

    def _parent_col_offset(self) -> int | None:
        return self._scope[-1].col_offset if self._scope else None

    def visit_ClassDef(self, node: ast.ClassDef) -> None:
        """Record a class and then inspect nested definitions."""
        qualname = self._qualname(node.name)
        bases = tuple(_unparse(item) for item in node.bases)
        signature = f"class {node.name}({', '.join(bases)})" if bases else f"class {node.name}"
        self.symbols.append(
            Symbol(
                concept_type="CodeClass",
                kind="class",
                name=node.name,
                qualname=qualname,
                line_start=node.lineno,
                col_offset=node.col_offset,
                line_end=node.end_lineno or node.lineno,
                parent_qualname=self._parent_qualname(),
                parent_line_start=self._parent_line_start(),
                parent_col_offset=self._parent_col_offset(),
                signature=signature,
                parameters=(),
                return_annotation="",
                docstring=ast.get_docstring(node, clean=False) or "",
                decorators=_decorators(node),
                bases=bases,
                fields=_class_fields(node),
                calls=(),
            )
        )
        with self._enter_scope(ScopeKind.CLASS, node.name, node.lineno, node.col_offset):
            self.generic_visit(node)

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        """Record a synchronous function or method."""
        self._visit_function(node)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        """Record an asynchronous function or method."""
        self._visit_function(node)

    def _visit_function(
        self,
        node: ast.FunctionDef | ast.AsyncFunctionDef,
    ) -> None:
        is_method = bool(self._scope and self._scope[-1].kind == ScopeKind.CLASS)
        parameters = _parameters(node)
        return_annotation = _unparse(node.returns)
        self.symbols.append(
            Symbol(
                concept_type="CodeMethod" if is_method else "CodeFunction",
                kind="method" if is_method else "function",
                name=node.name,
                qualname=self._qualname(node.name),
                line_start=node.lineno,
                col_offset=node.col_offset,
                line_end=node.end_lineno or node.lineno,
                parent_qualname=self._parent_qualname(),
                parent_line_start=self._parent_line_start(),
                parent_col_offset=self._parent_col_offset(),
                signature=_signature(node, parameters, return_annotation),
                parameters=parameters,
                return_annotation=return_annotation,
                docstring=ast.get_docstring(node, clean=False) or "",
                decorators=_decorators(node),
                bases=(),
                fields=(),
                calls=_calls(node),
            )
        )
        with self._enter_scope(ScopeKind.FUNCTION, node.name, node.lineno, node.col_offset):
            self.generic_visit(node)

    def visit_Import(self, node: ast.Import) -> None:
        """Record an import statement without claiming resolution."""
        self.imports.append(
            ImportRecord(
                targets=tuple(alias.name for alias in node.names),
                line_start=node.lineno,
                line_end=node.end_lineno or node.lineno,
                col_offset=node.col_offset,
            )
        )

    def visit_ImportFrom(self, node: ast.ImportFrom) -> None:
        """Record a from-import statement without claiming resolution."""
        prefix = "." * node.level + (node.module or "")
        separator = "" if not prefix or prefix.endswith(".") else "."
        targets = tuple(
            f"{prefix}{separator}{alias.name}" if prefix else alias.name for alias in node.names
        )
        self.imports.append(
            ImportRecord(
                targets=targets,
                line_start=node.lineno,
                line_end=node.end_lineno or node.lineno,
                col_offset=node.col_offset,
            )
        )


class RecipeError(ValueError):
    """Expected user-facing recipe failure."""


def fail(message: str) -> NoReturn:
    """Raise an expected recipe failure with a prebuilt message."""
    raise RecipeError(message)


def module_name(path: PurePosixPath) -> str:
    """Convert a source-relative path into a dotted Python module name."""
    parts = list(path.with_suffix("").parts)
    if parts and parts[-1] == "__init__":
        parts.pop()
    return ".".join(parts) or path.stem


def slug(value: str) -> str:
    """Create a deterministic human-readable filename component."""
    compact = re.sub(r"[^A-Za-z0-9]+", "-", value).strip("-").lower()
    return compact[:72] or "item"


def stable_filename(label: str, identity: str) -> str:
    """Create a collision-resistant deterministic Markdown filename."""
    digest = hashlib.sha256(identity.encode()).hexdigest()[:10]
    return f"{slug(label)}-{digest}.md"


def is_under(path: Path, parent: Path) -> bool:
    """Return whether path is equal to or below parent."""
    try:
        path.relative_to(parent)
    except ValueError:
        return False
    return True


def discover_python_files(
    source_root: Path,
    output_root: Path,
    ignored_dirs: frozenset[str],
    excluded_paths: tuple[Path, ...] = (),
) -> list[Path]:
    """Discover deterministic source input while skipping generated/vendor trees."""
    output_resolved = output_root.resolve()
    excluded_resolved = (output_resolved, *(path.resolve() for path in excluded_paths))
    files: list[Path] = []
    for path in source_root.rglob("*.py"):
        if not path.is_file():
            continue
        resolved = path.resolve()
        if any(is_under(resolved, excluded) for excluded in excluded_resolved):
            continue
        relative = path.relative_to(source_root)
        if any(part in ignored_dirs for part in relative.parts[:-1]):
            continue
        files.append(path)
    return sorted(files, key=lambda item: item.relative_to(source_root).as_posix())


def parse_modules(
    source_root: Path,
    paths: list[Path],
) -> tuple[ModuleRecord, ...]:
    """Parse every source file before output mutation to preserve atomic failure."""
    records: list[ModuleRecord] = []
    errors: list[str] = []
    for path in paths:
        relative = PurePosixPath(path.relative_to(source_root).as_posix())
        try:
            text = path.read_text(encoding="utf-8")
            tree = ast.parse(text, filename=str(relative))
        except (OSError, SyntaxError, UnicodeDecodeError) as exc:
            errors.append(f"{relative}: {exc}")
            continue
        visitor = PythonFacts()
        visitor.visit(tree)
        records.append(
            ModuleRecord(
                source_path=relative.as_posix(),
                module_name=module_name(relative),
                docstring=ast.get_docstring(tree, clean=False) or "",
                symbols=tuple(visitor.symbols),
                imports=tuple(visitor.imports),
            )
        )
    if errors:
        message = "\n".join(f"- {item}" for item in errors)
        fail(f"source parsing failed; no output was written:\n{message}")
    return tuple(records)


def frontmatter_text(fields: dict[str, str | list[str]]) -> str:
    """Serialize JSON, a strict YAML subset, for deterministic frontmatter."""
    return json.dumps(fields, ensure_ascii=False, indent=2, sort_keys=True)


def write_concept(
    path: Path,
    fields: dict[str, str | list[str]],
    body: str,
) -> None:
    """Write one deterministic OKF Markdown concept."""
    path.parent.mkdir(parents=True, exist_ok=True)
    content = f"---\n{frontmatter_text(fields)}\n---\n\n{body.rstrip()}\n"
    path.write_text(content, encoding="utf-8")


def prepare_output(
    source_root: Path,
    output_root: Path,
    *,
    force: bool,
) -> None:
    """Validate destructive boundaries and prepare an empty destination."""
    source_resolved = source_root.resolve()
    output_resolved = output_root.resolve()
    filesystem_root = Path(output_resolved.anchor)

    if output_resolved == filesystem_root:
        fail("refusing to use a filesystem root as output")
    if output_resolved == source_resolved or is_under(source_resolved, output_resolved):
        fail("output must not be the source root or one of its ancestors")

    if output_root.exists():
        if not output_root.is_dir():
            fail(f"output exists and is not a directory: {output_root}")
        if any(output_root.iterdir()):
            if not force:
                fail("output is not empty; pass --force to replace it")
            shutil.rmtree(output_root)
    output_root.mkdir(parents=True, exist_ok=True)


def _parameter_lines(parameters: tuple[Parameter, ...]) -> list[str]:
    """Render parameter metadata as an agent-readable table."""
    if not parameters:
        return []
    lines = [
        "",
        "## Parameters",
        "",
        "| Name | Kind | Type | Default |",
        "| --- | --- | --- | --- |",
    ]
    lines.extend(
        f"| `{item.name}` | `{item.kind}` | `{item.annotation or '—'}` | `{item.default or '—'}` |"
        for item in parameters
    )
    return lines


def _field_lines(fields: tuple[Field, ...]) -> list[str]:
    """Render class fields as compact structured evidence."""
    if not fields:
        return []
    lines = [
        "",
        "## Fields",
        "",
        "| Name | Type | Default | Line |",
        "| --- | --- | --- | ---: |",
    ]
    lines.extend(
        f"| `{item.name}` | `{item.annotation or '—'}` | `{item.default or '—'}` | {item.line} |"
        for item in fields
    )
    return lines


def _symbol_body(
    symbol: Symbol,
    module_path: str,
    module_file: str,
    parent_file: str | None,
    children: tuple[tuple[Symbol, str], ...],
) -> str:
    """Render rich symbol context without duplicating the full source body."""
    body = [
        f"# {symbol.qualname}",
        "",
        f"Defined in [{module_path}](../modules/{module_file}) at lines "
        f"{symbol.line_start}-{symbol.line_end}.",
        "",
        "## Signature",
        "",
        f"`{symbol.signature}`",
    ]
    if parent_file is not None and symbol.parent_qualname is not None:
        body.extend(["", f"Parent: [{symbol.parent_qualname}](../symbols/{parent_file})."])
    if children:
        body.extend(["", "## Lexical children", ""])
        body.extend(
            f"- [{child.qualname}](../symbols/{child_file}) — {child.kind}"
            for child, child_file in children
        )
    if symbol.docstring:
        body.extend(["", "## Docstring", "", symbol.docstring])
    if symbol.decorators:
        body.extend(["", "## Decorators", "", *[f"- `{item}`" for item in symbol.decorators]])
    if symbol.bases:
        body.extend(["", "## Bases", "", *[f"- `{item}`" for item in symbol.bases]])
    body.extend(_parameter_lines(symbol.parameters))
    if symbol.return_annotation:
        body.extend(["", "## Returns", "", f"`{symbol.return_annotation}`"])
    body.extend(_field_lines(symbol.fields))
    if symbol.calls:
        body.extend(
            [
                "",
                "## Syntactic calls",
                "",
                "These are observed call expressions, not resolved dispatch edges.",
                "",
            ]
        )
        body.extend(
            f"- `{item.expression}` (callee `{item.callee}`, lines "
            f"{item.line_start}-{item.line_end})"
            for item in symbol.calls
        )
    return "\n".join(body)


SymbolKey = tuple[str, str, int, int]
ImportKey = tuple[str, int, int, tuple[str, ...]]
CallKey = tuple[str, str, int, int, int, int, str]


@dataclass(frozen=True)
class _BundleIndex:
    """Deterministic path and cross-reference lookup tables for bundle planning."""

    module_files: dict[str, str]
    symbol_files: dict[SymbolKey, str]
    import_files: dict[ImportKey, str]
    call_files: dict[CallKey, str]
    candidates_by_name: dict[str, list[tuple[str, Symbol]]]
    children_by_parent: dict[SymbolKey, list[Symbol]]


@dataclass(frozen=True)
class PlannedConcept:
    """One immutable concept file ready to be written to the output bundle."""

    relative_path: PurePosixPath
    fields: dict[str, str | list[str]]
    body: str


@dataclass(frozen=True)
class EmissionPlan:
    """Complete deterministic bundle emission plan prior to any disk writes."""

    concepts: tuple[PlannedConcept, ...]
    index_text: str
    counts: dict[str, int]


def _symbol_key(module_path: str, symbol: Symbol) -> SymbolKey:
    return (module_path, symbol.qualname, symbol.line_start, symbol.col_offset)


def _import_key(module_path: str, item: ImportRecord) -> ImportKey:
    return (module_path, item.line_start, item.col_offset, item.targets)


def _call_key(module_path: str, symbol: Symbol, call: CallObservation) -> CallKey:
    return (
        module_path,
        symbol.qualname,
        symbol.line_start,
        symbol.col_offset,
        call.line_start,
        call.col_offset,
        call.expression,
    )


def _build_bundle_index(modules: tuple[ModuleRecord, ...]) -> _BundleIndex:
    """Build deterministic filenames and lookup maps before planning documents."""
    module_files: dict[str, str] = {}
    symbol_files: dict[SymbolKey, str] = {}
    import_files: dict[ImportKey, str] = {}
    call_files: dict[CallKey, str] = {}
    candidates_by_name: dict[str, list[tuple[str, Symbol]]] = {}
    children_by_parent: dict[SymbolKey, list[Symbol]] = {}

    for module in modules:
        stem = PurePosixPath(module.source_path).stem
        module_files[module.source_path] = stable_filename(stem, f"module|{module.source_path}")
        for symbol in module.symbols:
            s_key = _symbol_key(module.source_path, symbol)
            symbol_files[s_key] = stable_filename(
                f"{stem}-{symbol.qualname}",
                f"{symbol.concept_type}|{module.source_path}|{symbol.qualname}|"
                f"{symbol.line_start}|{symbol.col_offset}",
            )
            candidates_by_name.setdefault(symbol.name, []).append((module.source_path, symbol))
            if (
                symbol.parent_qualname is not None
                and symbol.parent_line_start is not None
                and symbol.parent_col_offset is not None
            ):
                p_key = (
                    module.source_path,
                    symbol.parent_qualname,
                    symbol.parent_line_start,
                    symbol.parent_col_offset,
                )
                children_by_parent.setdefault(p_key, []).append(symbol)
            for call in symbol.calls:
                c_key = _call_key(module.source_path, symbol, call)
                call_files[c_key] = stable_filename(
                    f"{stem}-{symbol.qualname}-call-{call.callee}",
                    "|".join(str(item) for item in ("call", *c_key)),
                )
        for item in module.imports:
            i_key = _import_key(module.source_path, item)
            import_files[i_key] = stable_filename(
                f"{stem}-import",
                f"import|{module.source_path}|{item.line_start}|{item.col_offset}|"
                f"{'|'.join(item.targets)}",
            )

    return _BundleIndex(
        module_files=module_files,
        symbol_files=symbol_files,
        import_files=import_files,
        call_files=call_files,
        candidates_by_name=candidates_by_name,
        children_by_parent=children_by_parent,
    )


def _plan_module_concept(module: ModuleRecord, index: _BundleIndex) -> PlannedConcept:
    """Plan one CodeModule concept document."""
    module_file = index.module_files[module.source_path]
    module_body = [
        f"# {module.source_path}",
        "",
        f"Python module `{module.module_name}`.",
    ]
    if module.docstring:
        module_body.extend(["", "## Docstring", "", module.docstring])
    if module.symbols:
        module_body.extend(["", "## Symbols", ""])
        for symbol in module.symbols:
            target = index.symbol_files[_symbol_key(module.source_path, symbol)]
            module_body.append(f"- [{symbol.qualname}](../symbols/{target}) — {symbol.kind}")
    if module.imports:
        module_body.extend(["", "## Imports", ""])
        for item in module.imports:
            target = index.import_files[_import_key(module.source_path, item)]
            module_body.append(f"- [{', '.join(item.targets)}](../imports/{target})")
    return PlannedConcept(
        relative_path=PurePosixPath("modules", module_file),
        fields={
            "type": "CodeModule",
            "title": module.source_path,
            "language": "python",
            "module": module.module_name,
            "source_path": module.source_path,
            "generated_by": GENERATED_BY,
        },
        body="\n".join(module_body),
    )


def _plan_symbol_concept(
    module: ModuleRecord,
    symbol: Symbol,
    index: _BundleIndex,
) -> PlannedConcept:
    """Plan one CodeClass, CodeFunction, or CodeMethod concept document."""
    module_file = index.module_files[module.source_path]
    s_key = _symbol_key(module.source_path, symbol)
    symbol_file = index.symbol_files[s_key]
    parent_file = None
    if (
        symbol.parent_qualname
        and symbol.parent_line_start is not None
        and symbol.parent_col_offset is not None
    ):
        parent_file = index.symbol_files.get(
            (
                module.source_path,
                symbol.parent_qualname,
                symbol.parent_line_start,
                symbol.parent_col_offset,
            )
        )
    child_symbols = tuple(
        (child, index.symbol_files[_symbol_key(module.source_path, child)])
        for child in index.children_by_parent.get(s_key, [])
    )
    fields: dict[str, str | list[str]] = {
        "type": symbol.concept_type,
        "title": symbol.qualname,
        "language": "python",
        "name": symbol.name,
        "qualname": symbol.qualname,
        "source_path": module.source_path,
        "line_start": str(symbol.line_start),
        "line_end": str(symbol.line_end),
        "signature": symbol.signature,
        "generated_by": GENERATED_BY,
    }
    if (
        parent_file is not None
        and symbol.parent_qualname is not None
        and symbol.parent_line_start is not None
    ):
        fields["parent_qualname"] = symbol.parent_qualname
        fields["parent_line_start"] = str(symbol.parent_line_start)
        fields["parent_symbol"] = f"symbols/{parent_file}"
    if child_symbols:
        fields["child_qualnames"] = [child.qualname for child, _ in child_symbols]
        fields["child_symbols"] = [f"symbols/{child_file}" for _, child_file in child_symbols]
    if symbol.decorators:
        fields["decorators"] = list(symbol.decorators)
    if symbol.bases:
        fields["bases"] = list(symbol.bases)
    if symbol.return_annotation:
        fields["return_annotation"] = symbol.return_annotation
    if symbol.parameters:
        fields["parameters"] = [item.render() for item in symbol.parameters]
    if symbol.fields:
        fields["fields"] = [item.name for item in symbol.fields]
    if symbol.calls:
        fields["calls_raw"] = [item.expression for item in symbol.calls]
    return PlannedConcept(
        relative_path=PurePosixPath("symbols", symbol_file),
        fields=fields,
        body=_symbol_body(symbol, module.source_path, module_file, parent_file, child_symbols),
    )


def _plan_call_concept(
    module: ModuleRecord,
    symbol: Symbol,
    call: CallObservation,
    index: _BundleIndex,
) -> PlannedConcept:
    """Plan one CodeCall concept document."""
    symbol_file = index.symbol_files[_symbol_key(module.source_path, symbol)]
    call_file = index.call_files[_call_key(module.source_path, symbol, call)]
    candidate_labels: list[str] = []
    candidate_links: list[str] = []
    for candidate_module, candidate in index.candidates_by_name.get(call.callee, []):
        candidate_file = index.symbol_files[_symbol_key(candidate_module, candidate)]
        label = f"{candidate_module}::{candidate.qualname}@{candidate.line_start}"
        candidate_labels.append(label)
        candidate_links.append(f"- [{label}](../symbols/{candidate_file})")
    status = ResolutionStatus.SYNTACTIC_UNRESOLVED.value
    body = [
        f"# {symbol.qualname} → {call.expression}",
        "",
        f"Observed in [{symbol.qualname}](../symbols/{symbol_file}) at lines "
        f"{call.line_start}-{call.line_end}.",
        "",
        f"Resolution status: `{status}`.",
        "",
        "The callee name/expression is syntax evidence. Name-matched "
        "candidates below are navigation hints, not dispatch claims.",
    ]
    if candidate_links:
        body.extend(["", "## Name-matched candidates", "", *candidate_links])
    return PlannedConcept(
        relative_path=PurePosixPath("calls", call_file),
        fields={
            "type": "CodeCall",
            "title": f"{symbol.qualname} → {call.expression}",
            "language": "python",
            "source_path": module.source_path,
            "caller": symbol.qualname,
            "caller_line_start": str(symbol.line_start),
            "callee": call.callee,
            "expression": call.expression,
            "line_start": str(call.line_start),
            "line_end": str(call.line_end),
            "resolution": status,
            "candidate_targets": candidate_labels,
            "generated_by": GENERATED_BY,
        },
        body="\n".join(body),
    )


def _plan_import_concept(
    module: ModuleRecord,
    item: ImportRecord,
    index: _BundleIndex,
) -> PlannedConcept:
    """Plan one CodeImport concept document."""
    module_file = index.module_files[module.source_path]
    import_file = index.import_files[_import_key(module.source_path, item)]
    status = ResolutionStatus.SYNTACTIC_UNRESOLVED.value
    return PlannedConcept(
        relative_path=PurePosixPath("imports", import_file),
        fields={
            "type": "CodeImport",
            "title": ", ".join(item.targets),
            "language": "python",
            "source_path": module.source_path,
            "targets": list(item.targets),
            "line_start": str(item.line_start),
            "line_end": str(item.line_end),
            "resolution": status,
            "generated_by": GENERATED_BY,
        },
        body="\n".join(
            [
                f"# {', '.join(item.targets)}",
                "",
                f"Declared in [{module.source_path}](../modules/{module_file}).",
                "",
                f"Resolution status: `{status}`.",
            ]
        ),
    )


def _render_index(modules: tuple[ModuleRecord, ...], index: _BundleIndex) -> str:
    """Render the root index.md content for the bundle."""
    lines = [
        "# Codebase OKF projection",
        "",
        "Derived from Python source by the `codebase-to-okf` recipe.",
        "",
        "## Modules",
        "",
    ]
    lines.extend(
        f"- [{module.source_path}](modules/{index.module_files[module.source_path]})"
        for module in modules
    )
    return "\n".join(lines).rstrip() + "\n"


def plan_bundle(modules: tuple[ModuleRecord, ...]) -> EmissionPlan:
    """Build a complete immutable emission plan before touching the filesystem."""
    index = _build_bundle_index(modules)
    concepts: list[PlannedConcept] = []
    seen_paths: set[PurePosixPath] = set()

    def _add(concept: PlannedConcept) -> None:
        if concept.relative_path in seen_paths:
            fail(f"concept path collision during emission planning: {concept.relative_path}")
        seen_paths.add(concept.relative_path)
        concepts.append(concept)

    for module in modules:
        _add(_plan_module_concept(module, index))
        for symbol in module.symbols:
            _add(_plan_symbol_concept(module, symbol, index))
            for call in symbol.calls:
                _add(_plan_call_concept(module, symbol, call, index))
        for item in module.imports:
            _add(_plan_import_concept(module, item, index))

    symbol_count = sum(len(module.symbols) for module in modules)
    import_count = sum(len(module.imports) for module in modules)
    call_count = sum(len(symbol.calls) for module in modules for symbol in module.symbols)
    counts = {
        "modules": len(modules),
        "symbols": symbol_count,
        "imports": import_count,
        "calls": call_count,
        "concepts": len(modules) + symbol_count + import_count + call_count,
    }
    return EmissionPlan(
        concepts=tuple(concepts),
        index_text=_render_index(modules, index),
        counts=counts,
    )


def write_emission_plan(output_root: Path, plan: EmissionPlan) -> dict[str, int]:
    """Write a prebuilt emission plan to disk without computing syntax facts."""
    for concept in plan.concepts:
        write_concept(output_root / concept.relative_path, dict(concept.fields), concept.body)
    (output_root / "index.md").write_text(plan.index_text, encoding="utf-8")
    return dict(plan.counts)


def emit_bundle(output_root: Path, modules: tuple[ModuleRecord, ...]) -> dict[str, int]:
    """Emit a conformant projection plus explicit syntax-level call observations."""
    return write_emission_plan(output_root, plan_bundle(modules))


def build_parser() -> argparse.ArgumentParser:
    """Build the standalone recipe CLI."""
    parser = argparse.ArgumentParser(description="Project a Python codebase into an OKF bundle.")
    parser.add_argument("source", type=Path, help="Python source tree")
    parser.add_argument("output", type=Path, help="OKF bundle destination")
    parser.add_argument(
        "--force",
        action="store_true",
        help="replace a non-empty output directory",
    )
    parser.add_argument(
        "--exclude-dir",
        action="append",
        default=[],
        help="additional directory name to exclude; may repeat",
    )
    parser.add_argument(
        "--exclude-path",
        action="append",
        type=Path,
        default=[],
        help="additional path to exclude from discovery; may repeat",
    )
    return parser


class _PromotionState(StrEnum):
    STAGING = "staging"
    BACKED_UP = "backed_up"
    PROMOTED = "promoted"
    ROLLED_BACK = "rolled_back"
    ROLLBACK_FAILED = "rollback_failed"


def _validate_output_boundary(source_root: Path, output_root: Path, *, force: bool) -> None:
    source_resolved = source_root.resolve()
    output_resolved = output_root.resolve()
    filesystem_root = Path(output_resolved.anchor)
    if output_resolved == filesystem_root:
        fail("refusing to use a filesystem root as output")
    if output_resolved == source_resolved or is_under(source_resolved, output_resolved):
        fail("output must not be the source root or one of its ancestors")
    if output_root.exists():
        if not output_root.is_dir():
            fail(f"output exists and is not a directory: {output_root}")
        if any(output_root.iterdir()) and not force:
            fail("output is not empty; pass --force to replace it")


def _promote_staging(staging_dir: Path, output_root: Path, *, force: bool) -> None:
    if not output_root.exists():
        staging_dir.rename(output_root)
        return
    if not output_root.is_dir():
        fail(f"output exists and is not a directory: {output_root}")
    if any(output_root.iterdir()) and not force:
        fail("output is not empty; pass --force to replace it")
    backup_holder = Path(
        tempfile.mkdtemp(
            prefix=f".{output_root.name[:40]}.okf-backup-",
            dir=output_root.parent,
        )
    )
    backup_path = backup_holder / "previous"
    state = _PromotionState.STAGING
    try:
        output_root.rename(backup_path)
        state = _PromotionState.BACKED_UP
        staging_dir.rename(output_root)
        state = _PromotionState.PROMOTED
    except OSError:
        if state == _PromotionState.BACKED_UP and backup_path.exists():
            try:
                backup_path.rename(output_root)
                state = _PromotionState.ROLLED_BACK
            except OSError:
                state = _PromotionState.ROLLBACK_FAILED
        raise
    finally:
        if state in {
            _PromotionState.STAGING,
            _PromotionState.PROMOTED,
            _PromotionState.ROLLED_BACK,
        }:
            shutil.rmtree(backup_holder, ignore_errors=True)


def main(argv: list[str] | None = None) -> int:
    """Run extraction, emission, validation, and a machine-readable summary."""
    args = build_parser().parse_args(argv)
    source_root = args.source.resolve()
    output_root = args.output.resolve()
    staging_holder: Path | None = None

    try:
        if not source_root.is_dir():
            fail(f"source is not a directory: {source_root}")
        _validate_output_boundary(source_root, output_root, force=args.force)
        ignored_dirs = frozenset({*DEFAULT_IGNORED_DIRS, *args.exclude_dir})
        excluded_paths = tuple(path.resolve() for path in args.exclude_path)
        paths = discover_python_files(source_root, output_root, ignored_dirs, excluded_paths)
        if not paths:
            fail("no Python source files found")
        modules = parse_modules(source_root, paths)
        plan = plan_bundle(modules)
        output_root.parent.mkdir(parents=True, exist_ok=True)
        staging_holder = Path(
            tempfile.mkdtemp(
                prefix=f".{output_root.name[:40]}.okf-stage-",
                dir=output_root.parent,
            )
        )
        staging_dir = staging_holder / "bundle"
        staging_dir.mkdir()
        counts = write_emission_plan(staging_dir, plan)
        report = validate_path(staging_dir)
        if not report.is_conformant:
            for violation in report.violations:
                if violation.severity.value == "error":
                    print(
                        f"{violation.path}: {violation.code}: {violation.message}",
                        file=sys.stderr,
                    )
            return 1
        _promote_staging(staging_dir, output_root, force=args.force)
    except (OSError, ValueError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    finally:
        if staging_holder is not None:
            shutil.rmtree(staging_holder, ignore_errors=True)

    warnings = sum(violation.severity.value == "warning" for violation in report.violations)
    print(
        json.dumps(
            {
                "source_files": len(paths),
                **counts,
                "warnings": warnings,
                "conformant": True,
                "output": str(output_root),
            },
            ensure_ascii=False,
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
