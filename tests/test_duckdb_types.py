"""Unit tests for the lossless DuckDB logical-type IR."""

from okf_parser.duckdb_types import logical_type_from_catalog


def test_catalog_type_ir_keeps_decimal_parameters_and_unknown_types() -> None:
    decimal = logical_type_from_catalog("DECIMAL(18,4)", numeric_precision=18, numeric_scale=4)
    future = logical_type_from_catalog("STRUCT(a INTEGER)")

    assert decimal.family == "decimal"
    assert decimal.precision == 18
    assert decimal.scale == 4
    assert future.family == "unsupported"
    assert future.sql == "STRUCT(a INTEGER)"


def test_catalog_type_ir_recurses_into_lists() -> None:
    logical = logical_type_from_catalog("UUID[]")

    assert logical.family == "list"
    assert logical.element is not None
    assert logical.element.family == "uuid"


def test_catalog_type_ir_ignores_non_decimal_and_outer_list_precision_scale() -> None:
    integer = logical_type_from_catalog("INTEGER", numeric_precision=32, numeric_scale=0)
    assert integer.family == "integer"
    assert integer.precision is None
    assert integer.scale is None

    decimal_list = logical_type_from_catalog("DECIMAL(9,2)[]", numeric_precision=9, numeric_scale=2)
    assert decimal_list.family == "list"
    assert decimal_list.precision is None
    assert decimal_list.scale is None
    assert decimal_list.element is not None
    assert decimal_list.element.family == "decimal"
    assert decimal_list.element.precision == 9
    assert decimal_list.element.scale == 2


def test_catalog_type_ir_parses_decimal_and_numeric_variants() -> None:
    one_arg = logical_type_from_catalog("DECIMAL(9)")
    assert (one_arg.family, one_arg.precision, one_arg.scale) == ("decimal", 9, 0)

    spaced = logical_type_from_catalog("DECIMAL (9, 2)")
    assert (spaced.family, spaced.precision, spaced.scale) == ("decimal", 9, 2)

    numeric = logical_type_from_catalog("NUMERIC(10, 3)")
    assert (numeric.family, numeric.precision, numeric.scale) == ("decimal", 10, 3)

    bare = logical_type_from_catalog("DECIMAL")
    assert (bare.family, bare.precision, bare.scale) == ("decimal", None, None)

    half_catalog = logical_type_from_catalog("DECIMAL(12, 4)", numeric_precision=12)
    assert (half_catalog.family, half_catalog.precision, half_catalog.scale) == ("decimal", 12, 4)


def test_decimal_logical_type_rejects_half_specified_or_negative_params() -> None:
    import pytest  # noqa: PLC0415

    from okf_parser.duckdb_types import DuckDBLogicalType  # noqa: PLC0415

    with pytest.raises(ValueError, match="both precision and scale"):
        DuckDBLogicalType("DECIMAL(18,2)", "decimal", precision=18, scale=None)
    with pytest.raises(ValueError, match="both precision and scale"):
        DuckDBLogicalType("DECIMAL(18,2)", "decimal", precision=None, scale=2)
    with pytest.raises(ValueError, match="non-negative"):
        DuckDBLogicalType("DECIMAL(-1,2)", "decimal", precision=-1, scale=2)
