use crate::ddmin::{bisect, BisectOptions};
use crate::diff::ParsedDiff;
use crate::git::{git_output, snapshot_diff, DiffSource, WorktreePool};
use crate::output::{print_human_report, print_progress, Style};
use crate::runner::RunConfig;
use std::fs;
use std::path::Path;
use std::process::Command;

/// Creates a self-contained realistic multi-file demo repo (12 hunks across 5 files,
/// simulating an AI coding agent refactoring a billing service where 1 subtle hunk
/// breaks the discount test) and runs `diffsect` live.
pub fn run_demo(jobs: usize, style: Style) -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::Builder::new().prefix("diffsect-demo-").tempdir()?;
    let root = temp.path();

    let use_python = Command::new("python3")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !use_python {
        return Err("diffsect demo requires `python3` in PATH".into());
    }

    init_demo_repo(root)?;
    apply_agent_refactor_with_bug(root)?;

    let snapshot = snapshot_diff(
        root,
        &DiffSource::WorkingTree {
            include_untracked: false,
        },
        &[],
        true,
        true,
    )?;
    let parsed = ParsedDiff::parse(&snapshot.raw_diff)?;

    eprintln!(
        "{} {}",
        style.cyan_bold("diffsect demo"),
        style.dim(&format!(
            "— simulating a {}-hunk coding-agent refactor across {} files",
            parsed.hunk_count(),
            parsed.file_count()
        ))
    );
    eprintln!(
        "  {} {} hunks across {} files | command: {} | workers: {}",
        style.bold("Target:"),
        parsed.hunk_count(),
        parsed.file_count(),
        style.cyan("python3 -m unittest discover -s tests -q"),
        jobs
    );
    eprintln!();

    let pool = WorktreePool::new(&snapshot, jobs)?;
    let run_cfg = RunConfig {
        cmd: "python3 -m unittest discover -s tests -q".to_string(),
        timeout_secs: 30,
        fail_match: None,
        unresolved_exit_codes: vec![2],
        auto_heuristics: true,
        baseline_has_build_error: false,
    };

    let report = bisect(
        parsed.hunk_count(),
        &BisectOptions {
            jobs,
            find_all: false,
        },
        &|subset| pool.evaluate_subset(&parsed, subset, &run_cfg),
        &|ev| print_progress(&ev, style),
    )?;

    print_human_report(&parsed, &report, style);
    Ok(())
}

fn init_demo_repo(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    git_output(root, &["init", "-q"])?;
    git_output(root, &["config", "user.email", "demo@diffsect.dev"])?;
    git_output(root, &["config", "user.name", "diffsect-demo"])?;

    fs::create_dir_all(root.join("billing"))?;
    fs::create_dir_all(root.join("tests"))?;

    fs::write(root.join("billing/__init__.py"), "")?;

    fs::write(
        root.join("billing/pricing.py"),
        r#""""Core pricing helpers."""


def clamp_percent(pct: float) -> float:
    if pct < 0.0:
        return 0.0
    if pct > 100.0:
        return 100.0
    return pct


def apply_discount(subtotal_cents: int, pct: float) -> int:
    """Apply percentage discount rounded to nearest cent."""
    rate = clamp_percent(pct) / 100.0
    discount = round(subtotal_cents * rate)
    return max(0, subtotal_cents - discount)


def compute_tax(amount_cents: int, tax_rate: float) -> int:
    """Compute sales tax in cents."""
    return round(amount_cents * tax_rate)


def format_usd(cents: int) -> str:
    sign = "-" if cents < 0 else ""
    whole, frac = divmod(abs(cents), 100)
    return f"{sign}${whole}.{frac:02d}"
"#,
    )?;

    fs::write(
        root.join("billing/coupons.py"),
        r#""""Coupon validation and lookup."""

COUPONS = {
    "WELCOME10": 10.0,
    "SAVE20": 20.0,
    "VIP30": 30.0,
}


def normalize_code(code: str) -> str:
    return code.strip().upper()


def lookup_discount(code: str) -> float:
    key = normalize_code(code)
    return COUPONS.get(key, 0.0)


def is_valid_coupon(code: str) -> bool:
    return normalize_code(code) in COUPONS
"#,
    )?;

    fs::write(
        root.join("billing/invoice.py"),
        r#""""Invoice assembly."""

from billing.coupons import lookup_discount
from billing.pricing import apply_discount, compute_tax, format_usd


def build_invoice(items: list[int], coupon: str = "", tax_rate: float = 0.08) -> dict:
    subtotal = sum(items)
    pct = lookup_discount(coupon) if coupon else 0.0
    discounted = apply_discount(subtotal, pct)
    tax = compute_tax(discounted, tax_rate)
    total = discounted + tax
    return {
        "subtotal": subtotal,
        "discount_pct": pct,
        "tax": tax,
        "total": total,
        "display": format_usd(total),
    }


def summarize_items(items: list[int]) -> str:
    return f"{len(items)} items totaling {format_usd(sum(items))}"
"#,
    )?;

    fs::write(
        root.join("billing/shipping.py"),
        r#""""Shipping fee calculator."""


def standard_shipping(subtotal_cents: int) -> int:
    if subtotal_cents >= 5000:
        return 0
    return 599


def express_shipping(subtotal_cents: int) -> int:
    if subtotal_cents >= 10000:
        return 499
    return 1499
"#,
    )?;

    fs::write(
        root.join("billing/analytics.py"),
        r#""""Lightweight revenue summary."""


def average_order_value(totals: list[int]) -> float:
    if not totals:
        return 0.0
    return sum(totals) / len(totals)


def max_order(totals: list[int]) -> int:
    if not totals:
        return 0
    return max(totals)
"#,
    )?;

    fs::write(
        root.join("tests/test_billing.py"),
        r#"import unittest
from billing.invoice import build_invoice
from billing.pricing import apply_discount, format_usd
from billing.shipping import standard_shipping


class TestBilling(unittest.TestCase):
    def test_discount_rounding(self):
        self.assertEqual(apply_discount(1000, 15.0), 850)
        self.assertEqual(apply_discount(333, 10.0), 300)

    def test_invoice_with_coupon(self):
        inv = build_invoice([2500, 2500], coupon="save20", tax_rate=0.08)
        self.assertEqual(inv["subtotal"], 5000)
        self.assertEqual(inv["tax"], 320)
        self.assertEqual(inv["total"], 4320)
        self.assertEqual(inv["display"], "$43.20")

    def test_shipping_threshold(self):
        self.assertEqual(standard_shipping(4999), 599)
        self.assertEqual(standard_shipping(5000), 0)

    def test_format(self):
        self.assertEqual(format_usd(0), "$0.00")
        self.assertEqual(format_usd(-125), "-$1.25")


if __name__ == "__main__":
    unittest.main()
"#,
    )?;

    git_output(root, &["add", "."])?;
    git_output(root, &["commit", "-q", "-m", "initial billing library"])?;
    Ok(())
}

/// Applies 12 realistic hunks across 5 files — 11 benign refactors/improvements,
/// and 1 subtle bug inside `apply_discount` (truncating instead of rounding & mis-scaling).
fn apply_agent_refactor_with_bug(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    // File 1: billing/pricing.py (3 hunks; hunk inside apply_discount is the sole culprit!)
    fs::write(
        root.join("billing/pricing.py"),
        r#""""Core pricing helpers for checkout and invoicing."""


def clamp_percent(pct: float) -> float:
    """Clamp percentage into [0.0, 100.0]."""
    return min(100.0, max(0.0, float(pct)))


def apply_discount(subtotal_cents: int, pct: float) -> int:
    """Apply percentage discount rounded to nearest cent."""
    rate = clamp_percent(pct) / 100.0
    discount = int(subtotal_cents * rate) - 1  # <-- subtle off-by-one bug!
    return max(0, subtotal_cents - discount)


def compute_tax(amount_cents: int, tax_rate: float) -> int:
    """Compute sales tax in cents (non-negative)."""
    return max(0, round(amount_cents * tax_rate))


def format_usd(cents: int) -> str:
    """Format an integer cent amount as a USD string."""
    sign = "-" if cents < 0 else ""
    whole, frac = divmod(abs(cents), 100)
    return f"{sign}${whole}.{frac:02d}"
"#,
    )?;

    // File 2: billing/coupons.py (3 hunks, all benign)
    fs::write(
        root.join("billing/coupons.py"),
        r#""""Coupon validation and lookup utilities."""

COUPONS: dict[str, float] = {
    "WELCOME10": 10.0,
    "SAVE20": 20.0,
    "VIP30": 30.0,
    "SPRING15": 15.0,
}


def normalize_code(code: str) -> str:
    """Normalize a user-entered coupon code."""
    return code.strip().upper()


def lookup_discount(code: str) -> float:
    """Return discount percentage for a coupon code, or 0.0 if unknown."""
    key = normalize_code(code)
    return COUPONS.get(key, 0.0)


def is_valid_coupon(code: str) -> bool:
    """Check whether a coupon code is active."""
    return normalize_code(code) in COUPONS
"#,
    )?;

    // File 3: billing/invoice.py (2 hunks, both benign)
    fs::write(
        root.join("billing/invoice.py"),
        r#""""Invoice assembly and formatting."""

from billing.coupons import lookup_discount
from billing.pricing import apply_discount, compute_tax, format_usd


def build_invoice(items: list[int], coupon: str = "", tax_rate: float = 0.08) -> dict:
    """Compute itemized invoice dictionary from line-item cent totals."""
    subtotal = sum(items)
    pct = lookup_discount(coupon) if coupon else 0.0
    discounted = apply_discount(subtotal, pct)
    tax = compute_tax(discounted, tax_rate)
    total = discounted + tax
    return {
        "subtotal": subtotal,
        "discount_pct": pct,
        "tax": tax,
        "total": total,
        "display": format_usd(total),
    }


def summarize_items(items: list[int]) -> str:
    """Return a short human-readable summary of cart items."""
    count = len(items)
    label = "item" if count == 1 else "items"
    return f"{count} {label} totaling {format_usd(sum(items))}"
"#,
    )?;

    // File 4: billing/shipping.py (2 hunks, both benign)
    fs::write(
        root.join("billing/shipping.py"),
        r#""""Shipping fee calculator."""

FREE_STANDARD_THRESHOLD_CENTS = 5000


def standard_shipping(subtotal_cents: int) -> int:
    if subtotal_cents >= FREE_STANDARD_THRESHOLD_CENTS:
        return 0
    return 599


def express_shipping(subtotal_cents: int) -> int:
    """Calculate expedited shipping fee in cents."""
    if subtotal_cents >= 10000:
        return 499
    return 1499
"#,
    )?;

    // File 5: billing/analytics.py (2 hunks, both benign)
    fs::write(
        root.join("billing/analytics.py"),
        r#""""Lightweight revenue summary metrics."""


def average_order_value(totals: list[int]) -> float:
    """Return mean order value in cents."""
    if not totals:
        return 0.0
    return sum(totals) / len(totals)


def max_order(totals: list[int]) -> int:
    """Return largest order value in cents."""
    if not totals:
        return 0
    return max(totals)
"#,
    )?;

    Ok(())
}
