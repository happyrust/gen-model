#!/usr/bin/env python3
"""Deterministic Batch 2 portable case migration lever (PR-7).

Reads the committed legacy `suite-manifest.json` and transforms the 38 self-built
Batch 2a/2b cases (zero production COPY, zero hardcoded refnos, zero {{WORLD_ANCHOR}})
into project-agnostic PML macros under `scripts/e3d/increment_suite/portable/cases/`
plus the canonical `scripts/e3d/increment_suite/portable/portable-manifest.json`.

Usage:
    python scripts/e3d/increment_suite/tools/migrate_portable_batch2.py
    python scripts/e3d/increment_suite/tools/migrate_portable_batch2.py --check
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys
from typing import Any

SUITE_DIR = pathlib.Path(__file__).resolve().parents[1]
PORTABLE_DIR = SUITE_DIR / "portable"
CASES_DIR = PORTABLE_DIR / "cases"
MANIFEST_OUT = PORTABLE_DIR / "portable-manifest.json"

# Exact Batch 2 membership from WP-6 case-buckets audit (31 Batch 2a + 7 Batch 2b = 38).
# Excluded from suite-manifest.json:
#   - 8 pipe/branch catalogue cases (Batch 4a, need WP-5 probe)
#   - 2 cross-DB cases H03-companion-move, F03-cross-db-copy (Batch 5a, need dual-DB)
BATCH_2B_IDS: frozenset[str] = frozenset({
    "A02-equi-copy",
    "B01-cyli-size",
    "C06-noz-move",
    "C06-nozz-move",
    "G02-pane-move",
    "G03-pave-move",
    "G04-frmw-rename",
})

W4_MAIN_DUAL_IDS: frozenset[str] = frozenset({
    "F03-cross-db-copy",
    "H03-companion-move",
})

W4_PIPELINE_DUAL_IDS: frozenset[str] = frozenset({
    "D8-room-panel-xdb",
    "D8-room-rename-xdb",
    "W9-two-db-one-save",
})

W4_SUPPORT_DUAL_IDS: frozenset[str] = frozenset({
    "C3-compre-hstu-xdb",
    "D11-compre-both-libs",
})

W4_DUAL_DB_BASE_LEG_FILES: frozenset[str] = frozenset({
    "create/cross_db_copy_apply.mac",
    "create/cross_db_copy_restore.mac",
    "h03/move_apply.mac",
    "h03/move_restore.mac",
    "pipeline/room_panel_xdb_apply.mac",
    "pipeline/room_panel_xdb_restore.mac",
    "pipeline/room_rename_xdb_apply.mac",
    "pipeline/room_rename_xdb_restore.mac",
    "pipeline/two_db_save_apply.mac",
    "pipeline/two_db_save_restore.mac",
})

W4_DUAL_DB_SUPP_LEG_FILES: frozenset[str] = frozenset({
    "support/compre_hstu_xdb_apply.mac",
    "support/compre_hstu_xdb_restore.mac",
    "support/compre_both_libs_apply.mac",
    "support/compre_both_libs_restore.mac",
})

W4_DUAL_DB_BASE_REPLACEMENTS: tuple[tuple[str, str], ...] = (
    ("=16190/0", "={{WORLD_REFNO_2}}"),
    ("/AIOS-SUITE-7998-Z", "{{RUN_PREFIX}}-W4-DB2-Z"),
    ("/AIOS-SUITE-7998-EQ", "{{RUN_PREFIX}}-W4-EQ-H03"),
    ("/AIOS-SUITE-7998", "{{RUN_PREFIX}}-W4-DB2"),
    ("/AIOS-SUITE-8000-Z", "{{RUN_PREFIX}}-W4-DB1-Z"),
    ("/AIOS-SUITE-EQ-A", "{{RUN_PREFIX}}-W4-EQ-A"),
    ("/AIOS-SUITE-EQ-X", "{{RUN_PREFIX}}-W4-EQ-X"),
    ("/AIOS-SUITE-T4-RM-R901-P1", "{{RUN_PREFIX}}-W4-RM-R901-P1"),
    ("/AIOS-SUITE-T4-RM-R901", "{{RUN_PREFIX}}-W4-RM-R901"),
    ("/AIOS-SUITE-T4-NOT-A-ROOM", "{{RUN_PREFIX}}-W4-NOT-ROOM"),
    ("/AIOS-SUITE-T4-X-STRU", "{{RUN_PREFIX}}-W4-RM-STRU"),
    ("/AIOS-SUITE-T4-EQ-MV", "{{RUN_PREFIX}}-W4-EQ-MV"),
    ("/AIOS-SUITE-T4-EQ-X", "{{RUN_PREFIX}}-W4-EQ-MV2"),
)

W4_DUAL_DB_SUPP_REPLACEMENTS: tuple[tuple[str, str], ...] = (
    ("/300-A-42/B1", "{{RUN_PREFIX}}-W4-SP-B1"),
    ("/PS-01-00194.1", "{{RUN_PREFIX}}-W4-SP-S1-A1"),
    ("/PS-01-00195.1", "{{RUN_PREFIX}}-W4-SP-S2-A1"),
    ("/PS-01-00196.1", "{{RUN_PREFIX}}-W4-SP-S3-A1"),
    ("/PS-01-00168/PLAT.1", "{{RUN_PREFIX}}-W4-SP-S4-PL1"),
    ("/A3B/PA300", "{{CATA_HSTU}}"),
    ("/A3B/PA250", "{{CATA_HSTU_2}}"),
    ("/A3B/PA40", "{{CATA_HSTU}}"),
    ("/A3B/PA50", "{{CATA_HSTU_2}}"),
)

W4_DUAL_DB_TAG_BY_LEG: dict[str, str] = {
    "create/cross_db_copy_apply.mac": "@both",
    "create/cross_db_copy_restore.mac": "@both",
    "h03/move_apply.mac": "@secondary",
    "h03/move_restore.mac": "@secondary",
    "pipeline/room_panel_xdb_apply.mac": "@secondary",
    "pipeline/room_panel_xdb_restore.mac": "@secondary",
    "pipeline/room_rename_xdb_apply.mac": "@secondary",
    "pipeline/room_rename_xdb_restore.mac": "@secondary",
    "pipeline/two_db_save_apply.mac": "@both",
    "pipeline/two_db_save_restore.mac": "@both",
    "support/compre_hstu_xdb_apply.mac": "@primary",
    "support/compre_hstu_xdb_restore.mac": "@primary",
    "support/compre_both_libs_apply.mac": "@both",
    "support/compre_both_libs_restore.mac": "@both",
}

W2_MAIN_PIPE_IDS: frozenset[str] = frozenset({
    "A01-bran-add-member",
    "A01-bran-copy",
    "A01-bran-del-member",
    "A01-bran-hpos",
    "A01-bran-reparent",
    "A09-spre-same",
    "C05-pipe-whole",
    "E04-spre-swap",
})

# Tier-A auto-restore eligible cases (scalar/local-pose true inverse per Q-D2 audit).
TIER_A_IDS: frozenset[str] = frozenset({
    "A01-two-roots",
    "A02-box-pos",
    "A07-desc",
    "A09-desc-same",
    "A09-ori-same",
    "A09-pos-same",
    "A09-xlen-same",
    "B01-cyli-size",
    "B01-resize",
    "B02-nbox-move",
    "B02-nbox-resize",
    "C01-compound",
    "C01-move",
    "C01-rot-e",
    "C01-rot-n",
    "C01-rot-u",
    "C06-noz-move",
    "C06-nozz-move",
    "D06-zone-move",
    "D06-zone-ori",
    "G01-room-member",
    "G02-pane-move",
    "G03-pave-move",
})

TIER_B_IDS: frozenset[str] = frozenset({
    "A07-rename",
    "G04-frmw-rename",
})

ROOM_ORACLE_IDS: frozenset[str] = frozenset({
    "G01-room-member",
    "G02-pane-move",
    "G03-pave-move",
    "G04-frmw-rename",
    "G05-sibling-sube-delete",
    "G06-sibling-frmw-delete",
    "D8-room-panel-xdb",
    "D8-room-rename-xdb",
    "D8-stress-room-bulk-members",
})

ATTR_ONLY_ORACLE_IDS: frozenset[str] = frozenset({
    "A07-desc",
    "A07-rename",
    "A09-desc-same",
    "A09-ori-same",
    "A09-pos-same",
    "A09-xlen-same",
    "A1-nk-eqa-func",
    "W3-save-nochange",
    "A1-meta-only",
    "A1-rename-case-only",
    "A10-uda-text",
    "A10-uda-unset",
    "A1-func-purp",
    "A1-member-rename",
    "A11-same-value",
    "A09-spre-same",
    "A1-container-rename",
    "A10-uda-member",
    "A10-uda-zone-reset",
    "W1-create-delete-unit",
    "D5-fixing-endatu",
    "D7-fixing-child-auto-prune",
    "A1-stress-bulk-attr-storm",
})

# CT-W3 / same-value SAVEWORK steps that legitimately leave DB state unchanged and may not advance sesno.
ALLOW_NOOP_SAVEWORK_IDS: frozenset[str] = frozenset({
    "W3-claim-unclaim-save",
    "W3-claim-kept",
    "W3-save-nochange",
    "A11-same-value",
    "A09-spre-same",
    "W1-create-delete-unit",
})

MULTI_SAVE_LEGS_BY_ID: dict[str, frozenset[str]] = {
    "W1-two-saves-one-session": frozenset({"window/two_saves_apply.mac"}),
}

W1_T3_CORE_IDS: frozenset[str] = frozenset({
    # T3-unnamed.json (5)
    "S4-unnamed-recreate",
    "A4-unnamed-attr",
    "S6-unnamed-add",
    "A4-unnamed-unit",
    "S1-copyof-unit",
    # T3-window.json (3)
    "W3-save-nochange",
    "A1-meta-only",
    "A4-attr-roundtrip",
    # T3-window2.json (1)
    "W1-two-saves-one-session",
    # T3-ident.json (8)
    "S4-unit-recreate-equi",
    "S4-member-recreate-changed",
    "S4-recreate-renamed",
    "A1-rename-case-only",
    "S6-member-recreate-moved",
    "S1-copyof-member",
    "S6-member-reorder",
    "S6-unnamed-reorder",
    # T3-ident2.json (4)
    "S5-box-rehome",
    "S5-zone-resite",
    "S5-named-between-unnamed",
    "S7-same-name-other-type",
    # T3-meta.json (2)
    "A1-func-purp",
    "A1-member-rename",
})

W1_T3_UDA_IDS: frozenset[str] = frozenset({
    "A10-uda-text",
    "A10-uda-unset",
    "A11-same-value",
})

W2_T3_PIPE_IDS: frozenset[str] = frozenset({
    "S4-unit-recreate-bran",
    "S4-unit-recreate-changed",
    "S2-succession",
    "S2-succession-autonamed",
    "S5-pipe-rezone",
    "S5-equi-rezone",
    "S7-changetype-inplace",
    "A1-container-rename",
    "A9-ref-backwrite",
    "A6-ref-target-recreate",
    "A6-ref-referrer-recreate",
    "A6-ref-target-rename",
    "A6-ref-target-delete",
    "W1-create-delete-unit",
})

W2_T3_UDA_IDS: frozenset[str] = frozenset({
    "A10-uda-member",
    "A10-uda-zone-reset",
})

W2_PIPECONN_IDS: frozenset[str] = frozenset({
    "A5-bran-conn-nozz",
    "A3-nozz-conn-move",
    "A5-bran-reconn",
})

W3_CABLE_IDS: frozenset[str] = frozenset({
    "D6-cable-rnode-move",
    "D6-cable-rnode-offs",
})

# Dual-DB cases moved from Wave 3 into w4-dual-db.

W3_SUPPORT_S6_OWNER_FILES: frozenset[str] = frozenset({
    "support/compre_samedb_pod_apply.mac",
    "support/compre_samedb_pod_restore.mac",
    "support/compre_own_change_apply.mac",
    "support/compre_own_change_restore.mac",
})

W3_SUPPORT_REPLACEMENTS: tuple[tuple[str, str], ...] = (
    ("/PS-01-00194/STRU-V1", "{{RUN_PREFIX}}-W3-SUPP-S6-V1"),
    ("/PS-01-00194/B1", "{{RUN_PREFIX}}-W3-SUPP-S1-B1"),
    ("/PS-01-00195.1", "{{RUN_PREFIX}}-W3-SUPP-CTRL-A1"),
    ("/PS-01-00196.1", "{{RUN_PREFIX}}-W3-SUPP-S2-A1"),
    ("/PS-01-00197.1", "{{RUN_PREFIX}}-W3-SUPP-S2B-A1"),
    ("/PS-01-00168/PLAT.1", "{{RUN_PREFIX}}-W3-SUPP-S4-PLAT"),
    ("/PS-01-00179.1", "{{RUN_PREFIX}}-W3-SUPP-S5-A1"),
    ("/PS-01-00217.4", "{{RUN_PREFIX}}-W3-SUPP-S3-A1"),
    ("/300-A-42/B1", "{{RUN_PREFIX}}-W3-SUPP-B1"),
    ("/100-D-20/B1", "{{RUN_PREFIX}}-W3-SUPP-B3"),
    ("/100-A-18/B1", "{{RUN_PREFIX}}-W3-SUPP-B2"),
    ("/ZONE-PIPING-AREA01", "{{RUN_PREFIX}}-W3-SUPP-PIPE-Z"),
    ("/AIOS-SUITE-T1-BULK", "{{RUN_PREFIX}}-W3-SUPP-BULK"),
    ("/AIOS-SUITE-T1-S7", "{{RUN_PREFIX}}-W3-SUPP-S7"),
    ("/A3B/PA300", "{{CATA_HSTU}}"),
    ("/A3B/PA250", "{{CATA_HSTU_2}}"),
    ("/A3B/PA40", "{{CATA_HSTU}}"),
    ("/A3B/PA50", "{{CATA_HSTU_2}}"),
    ("/A1A/PA100", "{{CATA_HSTU}}"),
    ("/A1A/PA80", "{{CATA_HSTU_2}}"),
    ("PSPE /A3B", "PSPE {{CATA_PSPE}}"),
    ("HPOS W 321869.83 N 310099.991 U 106766.5", "HPOS E 0 N 0 U 2100"),
    ("HPOS W 321869.83 N 310099.991 U 106666.5", "HPOS E 0 N 0 U 2000"),
    ("POS W 312662.167 N 310099.991 U 106720.458", "POS E 3000 N 0 U 2100"),
    ("POS W 312662.167 N 310099.991 U 106620.458", "POS E 3000 N 0 U 2000"),
    ("HPOS W 321000 N 312000 U 106000", "HPOS E 0 N 0 U 2500"),
    ("TPOS W 318000 N 312000 U 106000", "TPOS E 3000 N 0 U 2500"),
)

W3_PJOI_APS_REPLACEMENTS: tuple[tuple[str, str], ...] = (
    ("=23550/379", "{{RUN_PREFIX}}-T2-PJ-APS-J03"),
    ("/SB3/PB1/4/POR/C01", "{{RUN_PREFIX}}-T2-PJ-APS-C01"),
    ("/SB3/PB1/4/N03", "{{RUN_PREFIX}}-T2-PJ-APS-N03"),
    ("=23550/1066", "{{RUN_PREFIX}}-T2-PJ-APS-J10"),
    ("=23550/1065", "{{RUN_PREFIX}}-T2-PJ-APS-N10"),
    ("/SB3/PANEL/1/COL/C03", "{{RUN_PREFIX}}-T2-PJ-APS-C03"),
    ("/SB3/PB1/4/POR/R01", "{{RUN_PREFIX}}-T2-PJ-APS-R01"),
    ("SPRE =21438/3354", "SPRE {{CATA_STRU_PJOI_SPRE_2}}"),
    ("SPRE =21438/3356", "SPRE {{CATA_STRU_PJOI_SPRE}}"),
)

W3_PJOI_CUT_IDS: frozenset[str] = frozenset({"D5-pjoi-desp-aps"})
W3_PJOI_FREE_IDS: frozenset[str] = frozenset({"D5-ctl-pjoi-free"})
W3_T5_JOINT_CUT_IDS: frozenset[str] = frozenset({"D5-stru-move-cross-frmw"})

_COMMENT_LEGACY_RE = re.compile(
    r"(?:ams7999|aps7166|/1RX02-[A-Za-z0-9_-]+|/1RB06-[A-Za-z0-9_-]+|"
    r"/1RS-[A-Za-z0-9_-]+|/1RCV[A-Za-z0-9_-]+|/C-OR-[A-Za-z0-9_-]+|"
    r"/SB3(?:/[A-Za-z0-9_-]+)+|/MDS(?:/[A-Za-z0-9_.-]+)+|"
    r"/SUPPORT/FRAMES(?:/[A-Za-z0-9_.-]+)+|/GW-HOLE-GW|/Endplates-[A-Za-z0-9_-]+|"
    r"/ACP1000-[A-Za-z0-9:_-]+|/SITE-PIPING-AREA01|/PS-01-[A-Za-z0-9./_-]+|"
    r"/100-[A-Z0-9-]+(?:/B\d+)?)",
    re.IGNORECASE,
)


def _sanitize_comment_line(line: str) -> str:
    """Strip legacy project specimen names and hardcoded refnos from portable -- comments."""
    for src, dst in W3_PJOI_APS_REPLACEMENTS:
        line = line.replace(src, dst)
    line = re.sub(r"=(?!0/0\b)\d+/\d+", "<portable-ref>", line)
    line = _COMMENT_LEGACY_RE.sub("<portable-specimen>", line)
    return line

W3_T5_STRU_IDS: frozenset[str] = frozenset({
    "D5-stru-move-cross-frmw",
    "D5-sjoi-jfre-delp",
    "D7-gensec-spine-move",
    "D7-fixing-delete-auto-prune",
})

W3_JOINT2_REPLACEMENTS: tuple[tuple[str, str], ...] = (
    ("/AIOS-SUITE-T2-J2-FX-FR1-GE2-JL1-PL1-FI1", "{{RUN_PREFIX}}-J2-FX-FI1"),
    ("/AIOS-SUITE-T2-J2-FX-FR1-GE2-JL1", "{{RUN_PREFIX}}-J2-FX-JL1"),
    ("/AIOS-SUITE-T2-J2-FX-FR1-GE1-SP1-PO2", "{{RUN_PREFIX}}-J2-FX-PO2"),
    ("/AIOS-SUITE-T2-J2-FE-FR1-GE2-EN1-FI1", "{{RUN_PREFIX}}-J2-FE-FI1"),
    ("/AIOS-SUITE-T2-J2-SJ-FR1-SC2-SN1-SJ1", "{{RUN_PREFIX}}-J2-SJ-SJ1"),
    ("/AIOS-SUITE-T2-J2-SJ-FR1-SC2-SN1", "{{RUN_PREFIX}}-J2-SJ-SN1"),
    ("/AIOS-SUITE-T2-J2-", "{{RUN_PREFIX}}-J2-"),
)

W3_JOINT2_LEG_FILES: frozenset[str] = frozenset({
    "joint/sjoi_spre_apply.mac",
    "joint/sjoi_spre_restore.mac",
    "joint/sjoi_beam_apply.mac",
    "joint/sjoi_beam_restore.mac",
    "joint/sjoi_host_apply.mac",
    "joint/sjoi_host_restore.mac",
    "joint/snod_zdis_apply.mac",
    "joint/snod_zdis_restore.mac",
    "joint/fixing_spre_apply.mac",
    "joint/fixing_spre_restore.mac",
    "joint/fixing_beam_apply.mac",
    "joint/fixing_beam_restore.mac",
    "joint/gensec_host_apply.mac",
    "joint/gensec_host_restore.mac",
    "joint/jldatu_zdis_apply.mac",
    "joint/jldatu_zdis_restore.mac",
    "joint/fixing_endatu_apply.mac",
    "joint/fixing_endatu_restore.mac",
    "joint/pjoi_desp_apply.mac",
    "joint/pjoi_desp_restore.mac",
    "joint/pjoi_spre_cut_apply.mac",
    "joint/pjoi_spre_cut_restore.mac",
    "joint/fixing_endatu_spre_apply.mac",
    "joint/fixing_endatu_spre_restore.mac",
    "joint/loosejoint_desp_apply.mac",
    "joint/loosejoint_desp_restore.mac",
    "joint/loosejoint_mixed_apply.mac",
    "joint/loosejoint_mixed_restore.mac",
    "joint/loosejoint_pnod_apply.mac",
    "joint/loosejoint_pnod_restore.mac",
    "joint/loosejoint_become_apply.mac",
    "joint/loosejoint_become_restore.mac",
})

W3_T5_CMPF_IDS: frozenset[str] = frozenset({
    "D3-cmpf-xy-move",
    "D3-cmpf-sbfi-desp",
    "D3-cmpf-z-noop",
    "D3-sbfi-delp-noop",
})

W3_T5_P6_STWALL_IDS: frozenset[str] = frozenset({
    "D3-stwall-fitt-zdis",
})

W3_T5_P6_COFI_IDS: frozenset[str] = frozenset({
    "D5-cmpf-cofi-cfra-pfre-move",
    "D5-cofi-pfre-clear",
})

# Local-coordinate rewrite needed for room/sibling_frmw_apply.mac so sibling PANE
# elements stay relative to SITE {{RUN_PREFIX}}-ROOT under any SITE_ORIGIN.
LOCALIZE_WRT_FILES: frozenset[str] = frozenset({
    "room/sibling_frmw_apply.mac",
})

HARDCODED_REFNO_RE = re.compile(r"(?:^|[\s(,'])(=(\d+)/(\d+))(?=$|[\s),'])")


def _slug(rel_path: str) -> str:
    stem = rel_path.replace("\\", "/")
    if stem.endswith(".mac"):
        stem = stem[:-4]
    return stem.replace("/", "_")


def _strip_section(label: str, text: str, start_marker: str, end_marker: str) -> str:
    """Remove lines [start_idx : end_idx) bounded by unique line-prefix markers."""
    lines = text.replace("\r\n", "\n").lstrip("\ufeff").splitlines()
    start_hits = [i for i, ln in enumerate(lines) if ln.lstrip().startswith(start_marker)]
    end_hits = [i for i, ln in enumerate(lines) if ln.lstrip().startswith(end_marker)]
    if len(start_hits) != 1:
        raise ValueError(f"{label}: expected 1 start marker {start_marker!r}, found {len(start_hits)}")
    if len(end_hits) != 1:
        raise ValueError(f"{label}: expected 1 end marker {end_marker!r}, found {len(end_hits)}")
    start_idx, end_idx = start_hits[0], end_hits[0]
    if end_idx <= start_idx:
        raise ValueError(f"{label}: end marker {end_marker!r} at {end_idx} precedes {start_marker!r} at {start_idx}")
    return "\n".join(lines[:start_idx] + lines[end_idx:]) + "\n"


def _replace_section(
    label: str,
    text: str,
    start_marker: str,
    end_marker: str,
    replacement_lines: list[str],
) -> str:
    """Replace lines [start_idx : end_idx) bounded by unique line-prefix markers."""
    lines = text.replace("\r\n", "\n").lstrip("\ufeff").splitlines()
    start_hits = [i for i, ln in enumerate(lines) if ln.lstrip().startswith(start_marker)]
    end_hits = [i for i, ln in enumerate(lines) if ln.lstrip().startswith(end_marker)]
    if len(start_hits) != 1:
        raise ValueError(f"{label}: expected 1 start marker {start_marker!r}, found {len(start_hits)}")
    if len(end_hits) != 1:
        raise ValueError(f"{label}: expected 1 end marker {end_marker!r}, found {len(end_hits)}")
    start_idx, end_idx = start_hits[0], end_hits[0]
    if end_idx <= start_idx:
        raise ValueError(f"{label}: end marker {end_marker!r} at {end_idx} precedes {start_marker!r} at {start_idx}")
    return "\n".join(lines[:start_idx] + replacement_lines + lines[end_idx:]) + "\n"


def _build_portable_bran_lines(
    bran_name: str,
    *,
    hpos: str,
    tpos: str,
    member_count: int = 9,
    m2_type: str = "ELBO",
) -> list[str]:
    """Emit a self-built portable BRAN with M1..M<member_count> (M2 is ELBO/BEND, rest FTUB)."""
    lines = [
        f"NEW BRAN {bran_name}",
        "PSPE {{CATA_PSPE}}",
        "HSTU {{CATA_HSTU}}",
        f"HPOS {hpos}",
        f"TPOS {tpos}",
        "HBOR 100",
        "TBOR 100",
        "HDIR E",
        "TDIR W",
        "HCON OPEN",
        "TCON OPEN",
    ]
    for i in range(1, member_count + 1):
        pos_e = i * 1000
        if i == 2:
            lines.append(f"NEW {m2_type} {bran_name}-M{i}")
            lines.append("SPRE {{CATA_ELBO_SPRE}}")
        else:
            lines.append(f"NEW FTUB {bran_name}-M{i}")
        lines.append(f"POS E {pos_e} N 0 U 0")
    lines.append(bran_name)
    lines.append("Q MEMB")
    return lines


def _build_w2_pipe_setup_8000() -> str:
    lines = [
        "-- Wave 2 管道前置（requires: pipe_spec, pipe_elbo）：在 {{RUN_PREFIX}}-8000-Z 下零 COPY 自建 PIPE-P + BRAN-S",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-PIPE-W2-ALIVE",
        "{{RUN_PREFIX}}-8000-Z",
        "VAR !old COLLECT ALL PIPE WITH (NAME EQ '{{RUN_PREFIX}}-PIPE-P') FOR CE",
        "DO !p VALUES !old",
        "  !!CE = !p.dbref()",
        "  DELETE PIPE",
        "ENDDO",
        "{{RUN_PREFIX}}-8000-Z",
        "NEW PIPE {{RUN_PREFIX}}-PIPE-P",
        "PSPE {{CATA_PSPE}}",
        "Q REF",
        "Q NAME",
    ]
    lines.extend(_build_portable_bran_lines("{{RUN_PREFIX}}-BRAN-S", hpos="E 0 N 0 U 0", tpos="E 10000 N 0 U 0", member_count=9))
    lines.extend([
        "SAVEWORK 'AIOS portable W2 pipe setup: PIPE-P + BRAN-S (9 self-built members)'",
        "$P PORTABLE-SETUP-PIPE-W2-DONE",
        "ALPHA LOG END",
    ])
    return "\n".join(lines) + "\n"


def _build_w2_ida_p1_pipe_overlay() -> str:
    lines = [
        "-- Wave 2 T5 p1 管道前置（在 ida_gaps_setup_w1_p1.mac 之后执行）：零 COPY 自建 T5-PIPE-R + T5-BRAN-R",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-T5-P1-PIPE-ALIVE",
        "{{RUN_PREFIX}}-T5-IDA-Z",
        "VAR !old COLLECT ALL PIPE WITH (NAME EQ '{{RUN_PREFIX}}-T5-PIPE-R') FOR CE",
        "DO !p VALUES !old",
        "  !!CE = !p.dbref()",
        "  DELETE PIPE",
        "ENDDO",
        "{{RUN_PREFIX}}-T5-IDA-Z",
        "NEW PIPE {{RUN_PREFIX}}-T5-PIPE-R",
        "PSPE {{CATA_PSPE}}",
        "Q REF",
        "Q NAME",
    ]
    lines.extend(_build_portable_bran_lines("{{RUN_PREFIX}}-T5-BRAN-R", hpos="E 140000 N 44000 U 0", tpos="E 145000 N 44000 U 0", member_count=4))
    lines.extend([
        "SAVEWORK 'AIOS portable W2 T5-p1 pipe overlay: T5-PIPE-R + T5-BRAN-R'",
        "$P PORTABLE-SETUP-T5-P1-PIPE-DONE",
        "ALPHA LOG END",
    ])
    return "\n".join(lines) + "\n"


def _build_w2_ida_p3_pipe_overlay() -> str:
    lines = [
        "-- Wave 2 T5 p3 管道前置（在 ida_gaps_setup_w1_p3.mac 之后执行）：零 COPY 自建 T5-P3-PIPE + T5-P3-BRAN-B1",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-T5-P3-PIPE-ALIVE",
        "{{RUN_PREFIX}}-T5-P3-Z-CTRL",
        "VAR !old COLLECT ALL PIPE WITH (NAME EQ '{{RUN_PREFIX}}-T5-P3-PIPE') FOR CE",
        "DO !p VALUES !old",
        "  !!CE = !p.dbref()",
        "  DELETE PIPE",
        "ENDDO",
        "{{RUN_PREFIX}}-T5-P3-Z-CTRL",
        "NEW PIPE {{RUN_PREFIX}}-T5-P3-PIPE",
        "PSPE {{CATA_PSPE}}",
        "Q REF",
        "Q NAME",
        "NEW BRAN {{RUN_PREFIX}}-T5-P3-BRAN",
        "PSPE {{CATA_PSPE}}",
        "HSTU {{CATA_HSTU}}",
        "HPOS E 180000 N 48000 U 0",
        "TPOS E 182000 N 48000 U 0",
        "HBOR 100",
        "TBOR 100",
        "HDIR E",
        "TDIR W",
        "HCON OPEN",
        "TCON OPEN",
        "NEW ELBO {{RUN_PREFIX}}-T5-P3-BRAN-B1",
        "POS E 181000 N 48000 U 0",
        "SPRE {{CATA_ELBO_SPRE}}",
        "Q REF",
        "Q NAME",
        "Q TYPE",
        "Q SPRE",
        "SAVEWORK 'AIOS portable W2 T5-p3 pipe overlay: T5-P3-PIPE + T5-P3-BRAN-B1'",
        "$P PORTABLE-SETUP-T5-P3-PIPE-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w2_t3_pipe_overlay() -> str:
    lines = [
        "-- Wave 2 T3 管道前置（在 ident_setup_t3_core.mac 之后执行）：在 EQ-CP 之后插入 T3-PIPE + T3-BRAN-R",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-T3-PIPE-ALIVE",
        "{{RUN_PREFIX}}-T3-Z",
        "VAR !old COLLECT ALL PIPE WITH (NAME EQ '{{RUN_PREFIX}}-T3-PIPE') FOR CE",
        "DO !p VALUES !old",
        "  !!CE = !p.dbref()",
        "  DELETE PIPE",
        "ENDDO",
        "{{RUN_PREFIX}}-T3-EQ-CP",
        "NEW PIPE {{RUN_PREFIX}}-T3-PIPE",
        "PSPE {{CATA_PSPE}}",
        "Q REF",
        "Q NAME",
    ]
    lines.extend(
        _build_portable_bran_lines(
            "{{RUN_PREFIX}}-T3-BRAN-R",
            hpos="E 100000 N 40000 U 6000",
            tpos="E 110000 N 40000 U 6000",
            member_count=9,
            m2_type="BEND",
        )
    )
    lines.extend([
        "{{RUN_PREFIX}}-T3-Z",
        "Q MEMB",
        "SAVEWORK 'AIOS portable W2 T3 pipe overlay: T3-PIPE + T3-BRAN-R (M2=BEND)'",
        "$P PORTABLE-SETUP-T3-PIPE-DONE",
        "ALPHA LOG END",
    ])
    return "\n".join(lines) + "\n"


def _build_w3_cable_setup() -> str:
    lines = [
        "-- Wave 3 self-built cable & cableway setup (zero production COPY)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-CABLE-ALIVE",
        "={{WORLD_REFNO}}",
        "VAR !old COLLECT ALL SITE WITH (NAME EQ '{{RUN_PREFIX}}-W3-CABLE') FOR CE",
        "DO !s VALUES !old",
        "  !!CE = !s.dbref()",
        "  DELETE SITE",
        "ENDDO",
        "={{WORLD_REFNO}}",
        "NEW SITE {{RUN_PREFIX}}-W3-CABLE",
        "POS {{SITE_ORIGIN}}",
        "!site = !!CE",
        "NEW ZONE {{RUN_PREFIX}}-W3-CABLE-Z",
        "!zone = !!CE",
        "NEW EQUI {{RUN_PREFIX}}-W3-CABLE-EQ1",
        "POS E 0 N 0 U 0",
        "NEW BOX {{RUN_PREFIX}}-W3-CABLE-B1",
        "XLEN 600 YLEN 600 ZLEN 600",
        "{{RUN_PREFIX}}-W3-CABLE-EQ1",
        "NEW ELCONN {{RUN_PREFIX}}-W3-CABLE-EC1",
        "POS E 0 N 0 U 500",
        "!!CE = !zone",
        "NEW EQUI {{RUN_PREFIX}}-W3-CABLE-EQ2",
        "POS E 12000 N 0 U 0",
        "NEW BOX {{RUN_PREFIX}}-W3-CABLE-B2",
        "XLEN 600 YLEN 600 ZLEN 600",
        "{{RUN_PREFIX}}-W3-CABLE-EQ2",
        "NEW ELCONN {{RUN_PREFIX}}-W3-CABLE-EC2",
        "POS E 0 N 0 U 500",
        "!!CE = !zone",
        "NEW CWAY {{RUN_PREFIX}}-W3-CW1",
        "NEW CWBRAN {{RUN_PREFIX}}-W3-CWB1",
        "VWIDTH 400 VHEIGHT 100 VSHAPE 1",
        "NEW RPATH {{RUN_PREFIX}}-W3-RP1",
        "NEW POINTR {{RUN_PREFIX}}-W3-PR1",
        "POS E 0 N 0 U 1200",
        "NEW POINTR {{RUN_PREFIX}}-W3-PR2",
        "POS E 12000 N 0 U 1200",
        "{{RUN_PREFIX}}-W3-CWB1",
        "NEW RTFEAT {{RUN_PREFIX}}-W3-RTF1",
        "NEW RNODE {{RUN_PREFIX}}-W3-RNODE-1",
        "RNTYPE TAKE",
        "ZDIS 5000",
        "XOFF 0",
        "YOFF 0",
        "ZOFF 0",
        "NEW RNODE {{RUN_PREFIX}}-W3-RNODE-2",
        "RNTYPE TAKE",
        "ZDIS 8000",
        "!!CE = !zone",
        "NEW CABLE {{RUN_PREFIX}}-W3-CBL-1",
        "STAREF {{RUN_PREFIX}}-W3-CABLE-EC1",
        "ENDREF {{RUN_PREFIX}}-W3-CABLE-EC2",
        "ROUTND {{RUN_PREFIX}}-W3-RNODE-1 {{RUN_PREFIX}}-W3-RNODE-2",
        "NEW RPATH {{RUN_PREFIX}}-W3-CBL-1-RP",
        "NEW EXTGEO {{RUN_PREFIX}}-W3-CBL-1-EG1",
        "STAREF {{RUN_PREFIX}}-W3-RNODE-1",
        "ENDREF {{RUN_PREFIX}}-W3-RNODE-2",
        "!!CE = !zone",
        "NEW CABLE {{RUN_PREFIX}}-W3-CBL-CTRL",
        "STAREF {{RUN_PREFIX}}-W3-CABLE-EC1",
        "ENDREF {{RUN_PREFIX}}-W3-CABLE-EC2",
        "SAVEWORK 'AIOS portable W3 cable setup: self-built CWAY/CWBRAN/RNODE/CABLE'",
        "$P PORTABLE-SETUP-W3-CABLE-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w3_support_setup() -> str:
    lines = [
        "-- Wave 3 self-built support + pipe COMPRE setup (zero production COPY)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-SUPP-ALIVE",
        "={{WORLD_REFNO}}",
        "VAR !old COLLECT ALL SITE WITH (NAME EQ '{{RUN_PREFIX}}-W3-SUPP') FOR CE",
        "DO !s VALUES !old",
        "  !!CE = !s.dbref()",
        "  DELETE SITE",
        "ENDDO",
        "={{WORLD_REFNO}}",
        "NEW SITE {{RUN_PREFIX}}-W3-SUPP",
        "POS {{SITE_ORIGIN}}",
        "!site = !!CE",
        "NEW ZONE {{RUN_PREFIX}}-W3-SUPP-PIPE-Z",
        "!pzone = !!CE",
        "NEW PIPE {{RUN_PREFIX}}-W3-SUPP-P1",
        "PSPE {{CATA_PSPE}}",
        "NEW BRAN {{RUN_PREFIX}}-W3-SUPP-B1",
        "HSTU {{CATA_HSTU}}",
        "HBOR 100",
        "TBOR 100",
        "HPOS E 0 N 0 U 2000",
        "TPOS E 6000 N 0 U 2000",
        "HDIR W",
        "TDIR E",
        "NEW TEE {{RUN_PREFIX}}-W3-SUPP-B1-TEE",
        "SPRE {{CATA_TEE_SPRE}}",
        "LSTU {{CATA_HSTU}}",
        "POS E 3000 N 0 U 2000",
        "!!CE = !pzone",
        "NEW PIPE {{RUN_PREFIX}}-W3-SUPP-P2",
        "PSPE {{CATA_PSPE}}",
        "NEW BRAN {{RUN_PREFIX}}-W3-SUPP-B2",
        "HSTU {{CATA_HSTU_2}}",
        "HBOR 100",
        "TBOR 100",
        "HPOS E 0 N 3000 U 2000",
        "TPOS E 6000 N 3000 U 2000",
        "HDIR W",
        "TDIR E",
        "!!CE = !pzone",
        "NEW PIPE {{RUN_PREFIX}}-W3-SUPP-P3",
        "PSPE {{CATA_PSPE}}",
        "NEW BRAN {{RUN_PREFIX}}-W3-SUPP-B3",
        "HSTU {{CATA_HSTU}}",
        "HBOR 100",
        "TBOR 100",
        "HPOS E 0 N 6000 U 2000",
        "TPOS E 6000 N 6000 U 2000",
        "HDIR W",
        "TDIR E",
        "!!CE = !site",
        "NEW ZONE {{RUN_PREFIX}}-W3-SUPP-Z",
        "!szone = !!CE",
        "NEW SUPPO {{RUN_PREFIX}}-W3-SUPP-S1",
        "NEW SUPC {{RUN_PREFIX}}-W3-SUPP-S1-B1",
        "HBOR 300",
        "TBOR 300",
        "HPOS E 2000 N 0 U 2000",
        "TPOS E 2000 N 0 U 1500",
        "NEW ANCI {{RUN_PREFIX}}-W3-SUPP-S1-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W3-SUPP-B1",
        "!!CE = !szone",
        "NEW SUPPO {{RUN_PREFIX}}-W3-SUPP-S2",
        "NEW SUPC {{RUN_PREFIX}}-W3-SUPP-S2-B1",
        "NEW ANCI {{RUN_PREFIX}}-W3-SUPP-S2-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W3-SUPP-B1-TEE",
        "!!CE = !szone",
        "NEW SUPPO {{RUN_PREFIX}}-W3-SUPP-S2B",
        "NEW SUPC {{RUN_PREFIX}}-W3-SUPP-S2B-B1",
        "NEW ANCI {{RUN_PREFIX}}-W3-SUPP-S2B-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W3-SUPP-B1-TEE",
        "!!CE = !szone",
        "NEW SUPPO {{RUN_PREFIX}}-W3-SUPP-S3",
        "NEW SUPC {{RUN_PREFIX}}-W3-SUPP-S3-B1",
        "NEW ANCI {{RUN_PREFIX}}-W3-SUPP-S3-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W3-SUPP-B2",
        "!!CE = !szone",
        "NEW SUPPO {{RUN_PREFIX}}-W3-SUPP-S4",
        "NEW TRUNNI {{RUN_PREFIX}}-W3-SUPP-S4-TR",
        "NEW PLAT {{RUN_PREFIX}}-W3-SUPP-S4-PLAT",
        "LSTU {{CATA_HSTU}}",
        "!!CE = !szone",
        "NEW SUPPO {{RUN_PREFIX}}-W3-SUPP-S5",
        "NEW SUPC {{RUN_PREFIX}}-W3-SUPP-S5-B1",
        "NEW ANCI {{RUN_PREFIX}}-W3-SUPP-S5-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W3-SUPP-S4-PLAT",
        "!!CE = !szone",
        "NEW SUPPO {{RUN_PREFIX}}-W3-SUPP-S6",
        "!s6 = !!CE",
        "NEW SUPC {{RUN_PREFIX}}-W3-SUPP-S6-B1",
        "NEW ANCI {{RUN_PREFIX}}-W3-SUPP-S6-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W3-SUPP-S4-PLAT",
        "!!CE = !s6",
        "NEW STRU {{RUN_PREFIX}}-W3-SUPP-S6-ST",
        "NEW FRMW {{RUN_PREFIX}}-W3-SUPP-S6-FR",
        "NEW SCTN {{RUN_PREFIX}}-W3-SUPP-S6-V1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 2000 N 3000 U 0",
        "POSE E 2000 N 3000 U 2000",
        "BANG 180",
        "!!CE = !szone",
        "NEW SUPPO {{RUN_PREFIX}}-W3-SUPP-CTRL",
        "NEW SUPC {{RUN_PREFIX}}-W3-SUPP-CTRL-B1",
        "NEW ANCI {{RUN_PREFIX}}-W3-SUPP-CTRL-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W3-SUPP-B1",
        "SAVEWORK 'AIOS portable W3 support setup: self-built SUPPO/ANCI/PLAT/SCTN + PIPE/TEE'",
        "$P PORTABLE-SETUP-W3-SUPP-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w4_dual_db_base_setup() -> str:
    """Build self-contained dual-DB baseline across primary (DB1) and secondary (DB2) worlds."""
    lines = [
        "-- Wave 4 dual-DB self-built baseline across DB1 ({{WORLD_REFNO}}) and DB2 ({{WORLD_REFNO_2}})",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W4-DUAL-BASE-ALIVE",
        "={{WORLD_REFNO}}",
        "VAR !old1 COLLECT ALL SITE WITH (NAME EQ '{{RUN_PREFIX}}-W4-DB1') FOR CE",
        "DO !s VALUES !old1",
        "  !!CE = !s.dbref()",
        "  DELETE SITE",
        "ENDDO",
        "={{WORLD_REFNO}}",
        "NEW SITE {{RUN_PREFIX}}-W4-DB1",
        "POS {{SITE_ORIGIN}}",
        "NEW ZONE {{RUN_PREFIX}}-W4-DB1-Z",
        "NEW EQUIPMENT {{RUN_PREFIX}}-W4-EQ-A",
        "POS E 40000 N 5000 U 0",
        "NEW BOX XLEN 800 YLEN 600 ZLEN 400",
        "POS E 0 N 0 U 0",
        "!!CE = !!CE.OWNER.OWNER",
        "NEW EQUIPMENT {{RUN_PREFIX}}-W4-EQ-RM1",
        "POS E 120000 N 60000 U 1000",
        "NEW BOX XLEN 150 YLEN 150 ZLEN 150",
        "NAME {{RUN_PREFIX}}-W4-BX-RM1",
        "!!CE = !!CE.OWNER.OWNER",
        "NEW EQUIPMENT {{RUN_PREFIX}}-W4-EQ-RM2",
        "POS E 130000 N 60000 U 1000",
        "NEW BOX XLEN 150 YLEN 150 ZLEN 150",
        "NAME {{RUN_PREFIX}}-W4-BX-RM2",
        "!!CE = !!CE.OWNER.OWNER",
        "NEW EQUIPMENT {{RUN_PREFIX}}-W4-EQ-MV",
        "POS E 125000 N 70000 U 0",
        "NEW BOX XLEN 800 YLEN 600 ZLEN 400",
        "NAME {{RUN_PREFIX}}-W4-BX-MV",
        "={{WORLD_REFNO_2}}",
        "VAR !old2 COLLECT ALL SITE WITH (NAME EQ '{{RUN_PREFIX}}-W4-DB2') FOR CE",
        "DO !s VALUES !old2",
        "  !!CE = !s.dbref()",
        "  DELETE SITE",
        "ENDDO",
        "={{WORLD_REFNO_2}}",
        "NEW SITE {{RUN_PREFIX}}-W4-DB2",
        "POS {{SITE_ORIGIN}}",
        "!s2 = !!CE",
        "NEW ZONE {{RUN_PREFIX}}-W4-DB2-Z",
        "NEW EQUIPMENT {{RUN_PREFIX}}-W4-EQ-H03",
        "POS E 45000 N 5000 U 0",
        "NEW BOX XLEN 800 YLEN 600 ZLEN 400",
        "NAME {{RUN_PREFIX}}-W4-BX-H03",
        "!!CE = !s2",
        "NEW ZONE {{RUN_PREFIX}}-W4-DB2-RMZ",
        "NEW STRU {{RUN_PREFIX}}-W4-RM-STRU",
        "!st = !!CE",
        "NEW FRMW {{RUN_PREFIX}}-W4-RM-R901",
        "NEW PANE {{RUN_PREFIX}}-W4-RM-R901-P1",
        "POS E 0 N 0 U 0",
        "NEW PLOO {{RUN_PREFIX}}-W4-RM-R901-PL",
        "HEIG 2000",
        "NEW PAVE {{RUN_PREFIX}}-W4-RM-R901-V1",
        "POS E 118000 N 58000 U 0",
        "NEW PAVE {{RUN_PREFIX}}-W4-RM-R901-V2",
        "POS E 122000 N 58000 U 0",
        "NEW PAVE {{RUN_PREFIX}}-W4-RM-R901-V3",
        "POS E 122000 N 62000 U 0",
        "NEW PAVE {{RUN_PREFIX}}-W4-RM-R901-V4",
        "POS E 118000 N 62000 U 0",
        "!!CE = !st",
        "NEW FRMW {{RUN_PREFIX}}-W4-RM-R902",
        "NEW PANE {{RUN_PREFIX}}-W4-RM-R902-P1",
        "POS E 0 N 0 U 0",
        "NEW PLOO {{RUN_PREFIX}}-W4-RM-R902-PL",
        "HEIG 2000",
        "NEW PAVE {{RUN_PREFIX}}-W4-RM-R902-V1",
        "POS E 128000 N 58000 U 0",
        "NEW PAVE {{RUN_PREFIX}}-W4-RM-R902-V2",
        "POS E 132000 N 58000 U 0",
        "NEW PAVE {{RUN_PREFIX}}-W4-RM-R902-V3",
        "POS E 132000 N 62000 U 0",
        "NEW PAVE {{RUN_PREFIX}}-W4-RM-R902-V4",
        "POS E 128000 N 62000 U 0",
        "!!CE = !s2",
        "NEW ZONE {{RUN_PREFIX}}-W4-DB2-EQZ",
        "NEW EQUIPMENT {{RUN_PREFIX}}-W4-EQ-MV2",
        "POS E 125000 N 75000 U 0",
        "NEW BOX XLEN 800 YLEN 600 ZLEN 400",
        "NAME {{RUN_PREFIX}}-W4-BX-MV2",
        "SAVEWORK 'AIOS portable W4 dual-DB baseline across primary and secondary DBs'",
        "$P PORTABLE-SETUP-W4-DUAL-BASE-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w4_dual_db_supp_setup() -> str:
    """Build cross-DB COMPRE support + pipe baseline across DB1 (pipe) and DB2 (supports)."""
    lines = [
        "-- Wave 4 dual-DB cross-DB COMPRE setup: pipe in DB1, SUPPO/ANCI/PLAT in DB2",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W4-DUAL-SUPP-ALIVE",
        "={{WORLD_REFNO}}",
        "VAR !old1 COLLECT ALL SITE WITH (NAME EQ '{{RUN_PREFIX}}-W4-SP-P') FOR CE",
        "DO !s VALUES !old1",
        "  !!CE = !s.dbref()",
        "  DELETE SITE",
        "ENDDO",
        "={{WORLD_REFNO}}",
        "NEW SITE {{RUN_PREFIX}}-W4-SP-P",
        "POS {{SITE_ORIGIN}}",
        "NEW ZONE {{RUN_PREFIX}}-W4-SP-PZ",
        "!pz = !!CE",
        "NEW PIPE {{RUN_PREFIX}}-W4-SP-P1",
        "PSPE {{CATA_PSPE}}",
        "NEW BRAN {{RUN_PREFIX}}-W4-SP-B1",
        "PSPE {{CATA_PSPE}}",
        "HSTU {{CATA_HSTU}}",
        "!hb1 = 100",
        "!hb1 = !!CE.HSTU.PBOR",
        "HANDLE ANY",
        "  !hb1 = 100",
        "ENDHANDLE",
        "IF (!hb1 LE 0) THEN",
        "  !hb1 = !!CE.HSTU.CATREF.PARA[1]",
        "  HANDLE ANY",
        "    !hb1 = 100",
        "  ENDHANDLE",
        "ENDIF",
        "IF (!hb1 LE 0) THEN",
        "  !hb1 = 100",
        "ENDIF",
        "HBOR $!hb1",
        "TBOR $!hb1",
        "HPOS E 0 N 0 U 2000",
        "TPOS E 6000 N 0 U 2000",
        "HDIR E",
        "TDIR W",
        "HCON OPEN",
        "TCON OPEN",
        "!!CE = !pz",
        "NEW PIPE {{RUN_PREFIX}}-W4-SP-P2",
        "PSPE {{CATA_PSPE}}",
        "NEW BRAN {{RUN_PREFIX}}-W4-SP-B2",
        "PSPE {{CATA_PSPE}}",
        "HSTU {{CATA_HSTU_2}}",
        "!hb2 = 100",
        "!hb2 = !!CE.HSTU.PBOR",
        "HANDLE ANY",
        "  !hb2 = 100",
        "ENDHANDLE",
        "IF (!hb2 LE 0) THEN",
        "  !hb2 = !!CE.HSTU.CATREF.PARA[1]",
        "  HANDLE ANY",
        "    !hb2 = 100",
        "  ENDHANDLE",
        "ENDIF",
        "IF (!hb2 LE 0) THEN",
        "  !hb2 = 100",
        "ENDIF",
        "HBOR $!hb2",
        "TBOR $!hb2",
        "HPOS E 0 N 3000 U 2000",
        "TPOS E 6000 N 3000 U 2000",
        "HDIR E",
        "TDIR W",
        "HCON OPEN",
        "TCON OPEN",
        "NEW TEE {{RUN_PREFIX}}-W4-SP-B1-T",
        "SPRE {{CATA_TEE_SPRE}}",
        "LSTU {{CATA_HSTU}}",
        "POS E 3000 N 3000 U 2000",
        "={{WORLD_REFNO_2}}",
        "VAR !old2 COLLECT ALL SITE WITH (NAME EQ '{{RUN_PREFIX}}-W4-SP-S') FOR CE",
        "DO !s VALUES !old2",
        "  !!CE = !s.dbref()",
        "  DELETE SITE",
        "ENDDO",
        "={{WORLD_REFNO_2}}",
        "NEW SITE {{RUN_PREFIX}}-W4-SP-S",
        "POS {{SITE_ORIGIN}}",
        "NEW ZONE {{RUN_PREFIX}}-W4-SP-SZ",
        "!sz = !!CE",
        "NEW SUPPO {{RUN_PREFIX}}-W4-SP-S1",
        "NEW SUPC {{RUN_PREFIX}}-W4-SP-S1-C1",
        "HBOR 100",
        "TBOR 100",
        "HPOS E 2000 N 0 U 2000",
        "TPOS E 2000 N 0 U 1500",
        "NEW ANCI {{RUN_PREFIX}}-W4-SP-S1-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W4-SP-B1",
        "!!CE = !sz",
        "NEW SUPPO {{RUN_PREFIX}}-W4-SP-S2",
        "NEW SUPC {{RUN_PREFIX}}-W4-SP-S2-C1",
        "HBOR 100",
        "TBOR 100",
        "HPOS E 4000 N 0 U 2000",
        "TPOS E 4000 N 0 U 1500",
        "NEW ANCI {{RUN_PREFIX}}-W4-SP-S2-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W4-SP-B1",
        "!!CE = !sz",
        "NEW SUPPO {{RUN_PREFIX}}-W4-SP-S3",
        "NEW SUPC {{RUN_PREFIX}}-W4-SP-S3-C1",
        "HBOR 100",
        "TBOR 100",
        "HPOS E 3000 N 0 U 2000",
        "TPOS E 3000 N 0 U 1500",
        "NEW ANCI {{RUN_PREFIX}}-W4-SP-S3-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W4-SP-B1-T",
        "!!CE = !sz",
        "NEW SUPPO {{RUN_PREFIX}}-W4-SP-S4",
        "NEW TRUNNI {{RUN_PREFIX}}-W4-SP-S4-TR",
        "NEW PLAT {{RUN_PREFIX}}-W4-SP-S4-PL1",
        "LSTU {{CATA_HSTU}}",
        "!!CE = !sz",
        "NEW SUPPO {{RUN_PREFIX}}-W4-SP-S5",
        "NEW SUPC {{RUN_PREFIX}}-W4-SP-S5-C1",
        "HBOR 100",
        "TBOR 100",
        "HPOS E 2000 N 3000 U 2000",
        "TPOS E 2000 N 3000 U 1500",
        "NEW ANCI {{RUN_PREFIX}}-W4-SP-S5-A1",
        "SPRE {{CATA_SUPP_ANCI_SPRE}}",
        "COMPRE {{RUN_PREFIX}}-W4-SP-S4-PL1",
        "SAVEWORK 'AIOS portable W4 dual-DB support+pipe setup'",
        "$P PORTABLE-SETUP-W4-DUAL-SUPP-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _rewrite_w3_line(rel_norm: str, raw: str, line: str) -> list[str] | None:
    """Rewrite a single legacy Wave 3/4 line into portable tokens; returns replacement lines or None to drop."""
    stripped = line.strip()
    is_comment = raw.lstrip().startswith("--")
    if rel_norm in W4_DUAL_DB_BASE_LEG_FILES and not is_comment:
        for src, dst in W4_DUAL_DB_BASE_REPLACEMENTS:
            line = line.replace(src, dst)
        if rel_norm == "pipeline/room_panel_xdb_restore.mac":
            line = line.replace("POS E 50000 N 0 U 0", "POS E 0 N 0 U 0")
        return [line]
    if rel_norm in W4_DUAL_DB_SUPP_LEG_FILES and not is_comment:
        for src, dst in W4_DUAL_DB_SUPP_REPLACEMENTS:
            line = line.replace(src, dst)
        if rel_norm == "support/compre_hstu_xdb_restore.mac" and stripped.startswith("SAVEWORK "):
            return ["{{RUN_PREFIX}}-W4-SP-B1", line]
        return [line]
    if rel_norm.startswith("cable/") and not is_comment:
        line = (
            line.replace("/CBLP-LTG-101-01D", "{{RUN_PREFIX}}-W3-CBL-1")
            .replace("/CWAY-AREA01-POWER_B7-RNODE-003", "{{RUN_PREFIX}}-W3-RNODE-1")
            .replace("ZDIS 10960", "ZDIS 5500")
            .replace("ZDIS 10460", "ZDIS 5000")
        )
        return [line]
    if rel_norm.startswith("support/") and not is_comment:
        if stripped == "/SITE-PIPING-AREA01":
            return ["={{WORLD_REFNO}}"]
        if stripped == "OWNER" and rel_norm in (
            "support/compre_bulk_apply.mac",
            "support/compre_bulk_restore.mac",
            "support/compre_bulk_copy_only_apply.mac",
            "support/compre_bulk_copy_only_restore.mac",
            "support/compre_target_own_setup.mac",
        ):
            return []
        s1_alias = "{{RUN_PREFIX}}-W3-SUPP-S6-A1" if rel_norm in W3_SUPPORT_S6_OWNER_FILES else "{{RUN_PREFIX}}-W3-SUPP-S1-A1"
        line = line.replace("/PS-01-00194.1", s1_alias)
        for src, dst in W3_SUPPORT_REPLACEMENTS:
            line = line.replace(src, dst)
        if stripped in ("HBOR 300", "TBOR 300") and rel_norm in ("support/compre_target_own_setup.mac", "support/compre_target_recreated_apply.mac"):
            line = line.replace("300", "100")
        out = [line]
        line_s = line.strip()
        if line_s.startswith("NEW SITE {{RUN_PREFIX}}-W3-SUPP-"):
            out.append("POS {{SITE_ORIGIN}}")
        if rel_norm in ("support/compre_bulk_apply.mac", "support/compre_bulk_copy_only_apply.mac") and stripped.startswith("$P SUITE-SUPPORT-") and stripped.endswith("-COPIED"):
            ballast = [
                "!bulkZ = !!CE",
                "DO !i FROM 1 TO 400",
                "  !bn = 2000 + !i * 800",
                "  !!CE = !bulkZ",
                "  NEW EQUIPMENT",
                "  POS E 0 N $!bn U 0",
                "  NEW BOX XLEN 400 YLEN 400 ZLEN 400",
                "ENDDO",
                line,
            ]
            return ballast
        return out
    if rel_norm.startswith("joint/") and not is_comment:
        if rel_norm in W3_JOINT2_LEG_FILES:
            for src, dst in W3_JOINT2_REPLACEMENTS:
                line = line.replace(src, dst)
            if rel_norm == "joint/sjoi_spre_apply.mac":
                line = line.replace("SPRE =15512/83152", "SPRE {{CATA_STRU_JOIN_SPRE_2}}")
            elif rel_norm == "joint/sjoi_spre_restore.mac":
                line = line.replace("SPRE =15512/83153", "SPRE {{CATA_STRU_JOIN_SPRE}}")
            elif rel_norm == "joint/fixing_spre_apply.mac":
                line = line.replace("SPRE =23704/1584486", "SPRE {{CATA_STRU_FIXI_SPRE_2}}")
            elif rel_norm == "joint/fixing_spre_restore.mac":
                line = line.replace("SPRE =23704/1584488", "SPRE {{CATA_STRU_FIXI_SPRE}}")
            elif rel_norm == "joint/pjoi_spre_cut_apply.mac" and stripped == "SPRE =23704/812452":
                return ["  SPRE {{CATA_STRU_PJOI_SPRE_2}}", "  CUTB 10"] if line.startswith(" ") else ["SPRE {{CATA_STRU_PJOI_SPRE_2}}", "CUTB 10"]
            elif rel_norm == "joint/pjoi_spre_cut_restore.mac" and stripped == "SPRE =23704/547896":
                return ["  SPRE {{CATA_STRU_PJOI_SPRE}}", "  CUTB 0"] if line.startswith(" ") else ["SPRE {{CATA_STRU_PJOI_SPRE}}", "CUTB 0"]
            elif rel_norm == "joint/fixing_endatu_spre_apply.mac":
                line = line.replace("SPRE =23704/812452", "SPRE {{CATA_STRU_FIXI_END_SPRE_2}}")
            elif rel_norm == "joint/fixing_endatu_spre_restore.mac":
                line = line.replace("SPRE =23704/763907", "SPRE {{CATA_STRU_FIXI_END_SPRE}}")
            elif rel_norm == "joint/pjoi_desp_apply.mac":
                line = line.replace("DESP 250 250 25 25 12 25", "DESP 40 20 270 280 0 0")
            elif rel_norm == "joint/pjoi_desp_restore.mac":
                line = line.replace("DESP 250 250 25 25 12 10", "DESP 20 10 270 280 0 0")
            elif rel_norm == "joint/loosejoint_become_apply.mac" and stripped == "SPRE =23704/572742":
                return ["  SPRE {{CATA_STRU_PJOI_LOOSE_SPRE}}", "  DESP 200 200"] if line.startswith(" ") else ["SPRE {{CATA_STRU_PJOI_LOOSE_SPRE}}", "DESP 200 200"]
            elif rel_norm == "joint/loosejoint_become_restore.mac" and stripped == "SPRE =23704/547896":
                return ["  SPRE {{CATA_STRU_PJOI_SPRE}}", "  CUTB 0", "  DESP 20 10 270 280 0 0"] if line.startswith(" ") else ["SPRE {{CATA_STRU_PJOI_SPRE}}", "CUTB 0", "DESP 20 10 270 280 0 0"]
            return [line]
        for src, dst in W3_PJOI_APS_REPLACEMENTS:
            line = line.replace(src, dst)
        return [line]
    return [line]


def _build_w3_pjoi_setup() -> str:
    lines = [
        "-- Wave 3 PJOI portable setup (replaces T2-pjoi and T2-pjoi-aps production elements)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-PJOI-ALIVE",
        "={{WORLD_REFNO}}",
        "VAR !old COLLECT ALL SITE WITH (NAME EQ '{{RUN_PREFIX}}-T2-PJOI') FOR CE",
        "DO !s VALUES !old",
        "  !!CE = !s.dbref()",
        "  DELETE SITE",
        "ENDDO",
        "={{WORLD_REFNO}}",
        "NEW SITE {{RUN_PREFIX}}-T2-PJOI",
        "POS {{SITE_ORIGIN}}",
        "NEW ZONE {{RUN_PREFIX}}-T2-PJOI-Z",
        "!zone = !!CE",
        "NEW STRU {{RUN_PREFIX}}-T2-PJ-A",
        "POS E 0 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-T2-PJ-A-F1",
        "!f1 = !!CE",
        "NEW PNOD {{RUN_PREFIX}}-T2-PJ-A-F1-N1",
        "NPOS E 63 N 0 U -42.3",
        "NEW PJOI {{RUN_PREFIX}}-T2-PJ-A-F1-N1-J1",
        "SPRE {{CATA_STRU_PJOI_SPRE}}",
        "OPDI W",
        "CUTP W",
        "DESP 20 10 270 280 0 0",
        "!!CE = !f1",
        "NEW SCTN {{RUN_PREFIX}}-T2-PJ-A-F1-S1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 63 N 0 U -42.3",
        "POSE E 2063 N 0 U -42.3",
        "JOIS {{RUN_PREFIX}}-T2-PJ-A-F1-N1-J1",
        "{{RUN_PREFIX}}-T2-PJ-A-F1-N1-J1",
        "CREF {{RUN_PREFIX}}-T2-PJ-A-F1-S1",
        "!!CE = !zone",
        "NEW STRU {{RUN_PREFIX}}-T2-PJ-B",
        "POS E 4000 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-T2-PJ-B-F1",
        "!fb = !!CE",
        "NEW PNOD {{RUN_PREFIX}}-T2-PJ-B-F1-N2",
        "!nb = !!CE",
        "NPOS E 0 N 0 U 0",
        "NEW PJOI {{RUN_PREFIX}}-T2-PJ-B-F1-N2-J1",
        "SPRE {{CATA_STRU_PJOI_SPRE}}",
        "OPDI U",
        "CUTP U",
        "DESP 20 10 270 280 0 0",
        "!!CE = !fb",
        "NEW SCTN {{RUN_PREFIX}}-T2-PJ-B-F1-S4",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 0 U 0",
        "POSE E 0 N 0 U 2000",
        "JOIS {{RUN_PREFIX}}-T2-PJ-B-F1-N2-J1",
        "{{RUN_PREFIX}}-T2-PJ-B-F1-N2-J1",
        "CREF {{RUN_PREFIX}}-T2-PJ-B-F1-S4",
        "!!CE = !zone",
        "NEW STRU {{RUN_PREFIX}}-T2-PJ-C",
        "POS E 8000 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-T2-PJ-C-F1",
        "!fc = !!CE",
        "NEW PNOD {{RUN_PREFIX}}-T2-PJ-C-F1-N1",
        "NPOS E 0 N 0 U 0",
        "NEW PJOI {{RUN_PREFIX}}-T2-PJ-C-F1-N1-J1",
        "SPRE {{CATA_STRU_PJOI_SPRE}}",
        "OPDI W",
        "CUTP W",
        "DESP 20 10 270 280 0 0",
        "!!CE = !fc",
        "NEW SCTN {{RUN_PREFIX}}-T2-PJ-C-F1-S1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 0 U 0",
        "POSE E 2000 N 0 U 0",
        "JOIS {{RUN_PREFIX}}-T2-PJ-C-F1-N1-J1",
        "{{RUN_PREFIX}}-T2-PJ-C-F1-N1-J1",
        "CREF {{RUN_PREFIX}}-T2-PJ-C-F1-S1",
        "!!CE = !fc",
        "NEW SCTN {{RUN_PREFIX}}-T2-PJ-C-SFREE",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 0 U -40",
        "POSE E -175 N 0 U -40",
        "!!CE = !zone",
        "NEW STRU {{RUN_PREFIX}}-T2-PJ-APS",
        "POS E 12000 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-T2-PJ-APS-F1",
        "!fa = !!CE",
        "NEW PNOD {{RUN_PREFIX}}-T2-PJ-APS-N03",
        "NPOS E 0 N 18000 U 6197.883",
        "NEW PJOI {{RUN_PREFIX}}-T2-PJ-APS-J03",
        "SPRE {{CATA_STRU_PJOI_SPRE}}",
        "OPDI D",
        "CUTP D",
        "DESP 20 10 270 280 0 0",
        "!!CE = !fa",
        "NEW SCTN {{RUN_PREFIX}}-T2-PJ-APS-C01",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 18000 U 0",
        "POSE E 0 N 18000 U 6197.883",
        "JOIE {{RUN_PREFIX}}-T2-PJ-APS-J03",
        "{{RUN_PREFIX}}-T2-PJ-APS-J03",
        "CREF {{RUN_PREFIX}}-T2-PJ-APS-C01",
        "!!CE = !fa",
        "NEW PNOD {{RUN_PREFIX}}-T2-PJ-APS-N10",
        "NPOS E -1250 N 1250 U 170",
        "NEW PJOI {{RUN_PREFIX}}-T2-PJ-APS-J10",
        "SPRE {{CATA_STRU_PJOI_SPRE}}",
        "OPDI U",
        "CUTP U",
        "DESP 20 10 270 280 0 0",
        "!!CE = !fa",
        "NEW SCTN {{RUN_PREFIX}}-T2-PJ-APS-C03",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E -1250 N 1250 U 170",
        "POSE E -1250 N 1250 U 5250",
        "JOIS {{RUN_PREFIX}}-T2-PJ-APS-J10",
        "{{RUN_PREFIX}}-T2-PJ-APS-J10",
        "CREF {{RUN_PREFIX}}-T2-PJ-APS-C03",
        "!!CE = !fa",
        "NEW SCTN {{RUN_PREFIX}}-T2-PJ-APS-R01",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 18000 U 6200",
        "POSE E 4000 N 18000 U 6200",
        "BANG 0",
        "SAVEWORK 'AIOS portable W3 PJOI setup: self-built T2-PJ-A/B/C + T2-PJ-APS'",
        "$P PORTABLE-SETUP-W3-PJOI-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w3_pjoi_aps_cut_overlay() -> str:
    lines = [
        "-- Wave 3 PJOI cut-joint overlay (appended after joint_setup_w3_pjoi.mac for cut-DESP case)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-PJOI-APS-CUT-ALIVE",
        "{{RUN_PREFIX}}-T2-PJ-APS-J03",
        "SPRE {{CATA_STRU_PJOI_CUT_SPRE}}",
        "OPDI D",
        "CUTP D",
        "CUTB 10",
        "DESP 20 10 270 280 0 0",
        "SAVEWORK 'AIOS portable W3 PJOI APS cut-joint overlay'",
        "$P PORTABLE-SETUP-W3-PJOI-APS-CUT-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w3_pjoi_free_overlay() -> str:
    lines = [
        "-- Wave 3 free PJOI overlay (appended after joint_setup_w3_pjoi.mac for D5-ctl-pjoi-free)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-PJOI-FREE-ALIVE",
        "{{RUN_PREFIX}}-T2-PJ-B-F1-N2",
        "!nb = !!CE",
        "VAR !old COLLECT ALL PJOI WITH (NAME EQ '{{RUN_PREFIX}}-T2-PJ-B-JFREE') FOR CE",
        "DO !j VALUES !old",
        "  !!CE = !j.dbref()",
        "  DELETE PJOI",
        "ENDDO",
        "!!CE = !nb",
        "NEW PJOI {{RUN_PREFIX}}-T2-PJ-B-JFREE",
        "SPRE {{CATA_STRU_PJOI_FREE_SPRE}}",
        "OPDI U",
        "CUTP U",
        "DESP 20 10 270 280 0 0",
        "DELP E 0 N 0 U 0",
        "SAVEWORK 'AIOS portable W3 free PJOI overlay'",
        "$P PORTABLE-SETUP-W3-PJOI-FREE-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w3_gensec_fixing_stru_lines(
    stru_prefix: str,
    pos: str,
    *,
    name_spine: bool = False,
    fixing_name: str | None = None,
) -> list[str]:
    """Build a self-built STRU -> FRMW -> GENSEC(JLDATU/PLDATU/FIXING) + GENSEC(JOIS) pair."""
    fixi_tok = fixing_name or f"{stru_prefix}-FR1-GE2-JL1-PL1-FI1"
    lines = [
        f"NEW STRU {stru_prefix}",
        f"POS {pos}",
        "ORI Y IS N AND Z IS U",
        f"NEW FRMW {stru_prefix}-FR1",
        "!fr = !!CE",
        f"NEW GENSEC {stru_prefix}-FR1-GE2",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "!ge2 = !!CE",
    ]
    if name_spine:
        lines.extend([
            f"NEW SPINE {stru_prefix}-SPINE",
            "YDIR N",
            f"NEW POINSP {stru_prefix}-POINSP1",
            "POS E 0 N 0 U 0",
            f"NEW POINSP {stru_prefix}-POINSP2",
            "POS E 0 N 0 U 2000",
        ])
    else:
        lines.extend([
            "NEW SPINE",
            "YDIR N",
            "NEW POINSP",
            "POS E 0 N 0 U 0",
            "NEW POINSP",
            "POS E 0 N 0 U 2000",
        ])
    lines.extend([
        "!!CE = !ge2",
        f"NEW JLDATU {stru_prefix}-FR1-GE2-JL1",
        "ZDIS 1000",
        f"NEW PLDATU {stru_prefix}-FR1-GE2-JL1-PL1",
        f"NEW FIXING {fixi_tok}",
        "SPRE {{CATA_STRU_FIXI_SPRE}}",
        "DESP 100 100 20 100 100 20",
        "!!CE = !fr",
        f"NEW GENSEC {stru_prefix}-FR1-GE1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "NEW SPINE",
        "NEW POINSP",
        "POS E 0 N 0 U 1000",
        "NEW POINSP",
        "POS E 2000 N 0 U 1000",
        f"{stru_prefix}-FR1-GE1",
        f"JOIS {fixi_tok}",
        fixi_tok,
        f"CREF {stru_prefix}-FR1-GE1",
    ])
    return lines


def _build_w3_ida_p1_stru_overlay() -> str:
    lines = [
        "-- Wave 3 T5 structural/fixing overlay (appended after ida_gaps_setup_w1_p1.mac)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-T5-P1-ALIVE",
        "{{RUN_PREFIX}}-T5-IDA-Z",
        "!z = !!CE",
        "!w3Strus = ARRAY()",
        "!w3Strus[1] = '{{RUN_PREFIX}}-T5-SJ-A'",
        "!w3Strus[2] = '{{RUN_PREFIX}}-T5-SJ-B'",
        "!w3Strus[3] = '{{RUN_PREFIX}}-T5-JFRE'",
        "!w3Strus[4] = '{{RUN_PREFIX}}-T5-GENSEC'",
        "!w3Strus[5] = '{{RUN_PREFIX}}-T5-PRUNE'",
        "DO !nm VALUES !w3Strus",
        "  VAR !old COLLECT ALL STRU WITH (NAME EQ '$!nm') FOR CE",
        "  DO !s VALUES !old",
        "    !!CE = !s.dbref()",
        "    DELETE STRU",
        "  ENDDO",
        "  !!CE = !z",
        "ENDDO",
        "NEW STRU {{RUN_PREFIX}}-T5-SJ-A",
        "POS E 144000 N 44000 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-T5-SJ-A-FR1",
        "NEW SCTN {{RUN_PREFIX}}-T5-SJ-A-FR1-SC2",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 0 U 0",
        "POSE E 0 N 0 U 2000",
        "NEW SNOD {{RUN_PREFIX}}-T5-SJ-A-FR1-SC2-SN1",
        "ZDIS 1000",
        "NEW SJOI {{RUN_PREFIX}}-T5-SJ-A-FR1-SC2-SN1-SJ1",
        "SPRE {{CATA_STRU_JOIN_SPRE}}",
        "CUTP W",
        "DESP 15 15 50 200 0 0",
        "!!CE = !z",
        "NEW STRU {{RUN_PREFIX}}-T5-SJ-B",
        "POS E 144000 N 44000 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-T5-SJ-B-FR1",
        "NEW SCTN {{RUN_PREFIX}}-T5-SJ-A-FR1-SC1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 0 U 1000",
        "POSE E 2000 N 0 U 1000",
        "JOIS {{RUN_PREFIX}}-T5-SJ-A-FR1-SC2-SN1-SJ1",
        "{{RUN_PREFIX}}-T5-SJ-A-FR1-SC2-SN1-SJ1",
        "CREF {{RUN_PREFIX}}-T5-SJ-A-FR1-SC1",
        "!!CE = !z",
        "NEW STRU {{RUN_PREFIX}}-T5-JFRE",
        "POS E 148000 N 44000 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-T5-JFRE-FR1",
        "!jf = !!CE",
        "NEW SCTN {{RUN_PREFIX}}-T5-JFRE-FR1-SC2",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 0 U 0",
        "POSE E 0 N 0 U 2000",
        "NEW SNOD {{RUN_PREFIX}}-T5-JFRE-FR1-SC2-SN1",
        "ZDIS 1000",
        "NEW SJOI {{RUN_PREFIX}}-T5-JFRE-FR1-SC2-SN1-SJ1",
        "SPRE {{CATA_STRU_JOIN_SPRE}}",
        "CUTP W",
        "DESP 15 15 50 200 0 0",
        "JFRE FALSE",
        "DELP E 0 N 0 U 0",
        "!!CE = !jf",
        "NEW SCTN {{RUN_PREFIX}}-T5-JFRE-FR1-SC1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 40 U 1000",
        "POSE E 2000 N 40 U 1000",
        "JOIS {{RUN_PREFIX}}-T5-JFRE-FR1-SC2-SN1-SJ1",
        "{{RUN_PREFIX}}-T5-JFRE-FR1-SC2-SN1-SJ1",
        "CREF {{RUN_PREFIX}}-T5-JFRE-FR1-SC1",
        "!!CE = !z",
    ]
    lines.extend(_build_w3_gensec_fixing_stru_lines("{{RUN_PREFIX}}-T5-GENSEC", "E 152000 N 44000 U 0", name_spine=True, fixing_name="{{RUN_PREFIX}}-T5-GN-FI1"))
    lines.append("!!CE = !z")
    lines.extend(_build_w3_gensec_fixing_stru_lines("{{RUN_PREFIX}}-T5-PRUNE", "E 156000 N 44000 U 0", fixing_name="{{RUN_PREFIX}}-T5-PR-FI1"))
    lines.extend([
        "SAVEWORK 'AIOS portable W3 T5 p1 overlay: SJ-A/B, JFRE, GENSEC, PRUNE'",
        "$P PORTABLE-SETUP-W3-T5-P1-DONE",
        "ALPHA LOG END",
    ])
    return "\n".join(lines) + "\n"


def _build_w3_ida_p1_cut_overlay() -> str:
    lines = [
        "-- Wave 3 T5 cut-joint overlay (appended after ida_gaps_setup_w3_p1.mac for cross-frmw SJOI cut)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-T5-P1-CUT-ALIVE",
        "{{RUN_PREFIX}}-T5-SJ-A-FR1-SC2-SN1-SJ1",
        "SPRE {{CATA_STRU_JOIN_CUT_SPRE}}",
        "CUTP W",
        "DESP 15 15 50 210 0 0",
        "SAVEWORK 'AIOS portable W3 T5 p1 cut-joint overlay'",
        "$P PORTABLE-SETUP-W3-T5-P1-CUT-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w3_joint2_setup() -> str:
    lines = [
        "-- Wave 3 joint2 portable setup (replaces T2-joint2 production templates across 5 subtrees)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-JOINT2-ALIVE",
        "={{WORLD_REFNO}}",
        "VAR !old COLLECT ALL SITE WITH (NAME EQ '{{RUN_PREFIX}}-JNT2') FOR CE",
        "DO !s VALUES !old",
        "  !!CE = !s.dbref()",
        "  DELETE SITE",
        "ENDDO",
        "={{WORLD_REFNO}}",
        "NEW SITE {{RUN_PREFIX}}-JNT2",
        "POS {{SITE_ORIGIN}}",
        "ORI Y IS N AND Z IS U",
        "NEW ZONE {{RUN_PREFIX}}-JNT2-Z",
        "!zone = !!CE",
        "-- 1. J2-SJ: SCTN + SNOD + SJOI + attached SCTN",
        "NEW STRU {{RUN_PREFIX}}-J2-SJ",
        "POS E 0 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-J2-SJ-FR1",
        "!sjf = !!CE",
        "NEW SCTN {{RUN_PREFIX}}-J2-SJ-FR1-SC2",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E -18.600000381469727 N -13.399999618530273 U 0",
        "POSE E -18.600000381469727 N -13.399999618530273 U -190",
        "NEW SNOD {{RUN_PREFIX}}-J2-SJ-SN1",
        "ZDIS 42.3",
        "NEW SJOI {{RUN_PREFIX}}-J2-SJ-SJ1",
        "SPRE {{CATA_STRU_JOIN_SPRE}}",
        "CUTP W",
        "DESP 25 25 150 200 100 100",
        "!!CE = !sjf",
        "NEW SCTN {{RUN_PREFIX}}-J2-SJ-FR1-SC1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N -13.399999618530273 U -42.3",
        "POSE E 1500 N -13.399999618530273 U -42.3",
        "BANG 0",
        "JOIS {{RUN_PREFIX}}-J2-SJ-SJ1",
        "{{RUN_PREFIX}}-J2-SJ-SJ1",
        "CREF {{RUN_PREFIX}}-J2-SJ-FR1-SC1",
        "-- 2. J2-FX: GENSEC + JLDATU + PLDATU + FIXING + attached GENSEC",
        "!!CE = !zone",
        "NEW STRU {{RUN_PREFIX}}-J2-FX",
        "POS E 4000 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-J2-FX-FR1",
        "!fxf = !!CE",
        "NEW GENSEC {{RUN_PREFIX}}-J2-FX-FR1-GE2",
        "POS E -18 N -17 U -60",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "!ge2 = !!CE",
        "NEW SPINE {{RUN_PREFIX}}-J2-FX-GE2-SP1",
        "YDIR N",
        "NEW POINSP {{RUN_PREFIX}}-J2-FX-GE2-PO1",
        "POS E 0 N 0 U 0",
        "NEW POINSP {{RUN_PREFIX}}-J2-FX-GE2-PO2",
        "POS E 0 N 0 U 200",
        "!!CE = !ge2",
        "NEW JLDATU {{RUN_PREFIX}}-J2-FX-JL1",
        "ZDIS 42.3",
        "NEW PLDATU {{RUN_PREFIX}}-J2-FX-JL1-PL1",
        "NEW FIXING {{RUN_PREFIX}}-J2-FX-FI1",
        "SPRE {{CATA_STRU_FIXI_SPRE}}",
        "DESP 100 100 20 100 100 20",
        "!!CE = !fxf",
        "NEW GENSEC {{RUN_PREFIX}}-J2-FX-FR1-GE1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "NEW SPINE {{RUN_PREFIX}}-J2-FX-FR1-GE1-SP1",
        "NEW POINSP {{RUN_PREFIX}}-J2-FX-GE1-PO1",
        "POS E -1000 N 0 U 0",
        "NEW POINSP {{RUN_PREFIX}}-J2-FX-PO2",
        "POS E 50.3 N 0 U 0",
        "{{RUN_PREFIX}}-J2-FX-FR1-GE1",
        "JOIS {{RUN_PREFIX}}-J2-FX-FI1",
        "{{RUN_PREFIX}}-J2-FX-FI1",
        "CREF {{RUN_PREFIX}}-J2-FX-FR1-GE1",
        "-- 3. J2-FE: GENSEC + ENDATU + FIXING + untouched sibling GENSEC",
        "!!CE = !zone",
        "NEW STRU {{RUN_PREFIX}}-J2-FE",
        "POS E 8000 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-J2-FE-FR1",
        "!fef = !!CE",
        "NEW GENSEC {{RUN_PREFIX}}-J2-FE-FR1-GE1",
        "POS E 0 N 1000 U 0",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "NEW SPINE {{RUN_PREFIX}}-J2-FE-GE1-SP1",
        "YDIR N",
        "NEW POINSP {{RUN_PREFIX}}-J2-FE-GE1-PO1",
        "POS E 0 N 0 U 0",
        "NEW POINSP {{RUN_PREFIX}}-J2-FE-GE1-PO2",
        "POS E 0 N 0 U 2000",
        "!!CE = !fef",
        "NEW GENSEC {{RUN_PREFIX}}-J2-FE-FR1-GE2",
        "POS E 0 N 0 U 0",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "!fe2 = !!CE",
        "NEW SPINE {{RUN_PREFIX}}-J2-FE-GE2-SP1",
        "YDIR N",
        "NEW POINSP {{RUN_PREFIX}}-J2-FE-GE2-PO1",
        "POS E 0 N 0 U 0",
        "NEW POINSP {{RUN_PREFIX}}-J2-FE-GE2-PO2",
        "POS E 0 N 0 U 2000",
        "!!CE = !fe2",
        "NEW ENDATU {{RUN_PREFIX}}-J2-FE-FR1-GE2-EN1",
        "ZDIS 0",
        "NEW FIXING {{RUN_PREFIX}}-J2-FE-FI1",
        "SPRE {{CATA_STRU_FIXI_END_SPRE}}",
        "DESP 80 80 10",
        "CREF {{RUN_PREFIX}}-J2-FE-FR1-GE2",
        "-- 4. J2-PJ: two claimed columns + unattached sibling SCTN",
        "!!CE = !zone",
        "NEW STRU {{RUN_PREFIX}}-J2-PJ",
        "POS E 16000 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-J2-PJ-FR1",
        "!pjf = !!CE",
        "NEW SCTN {{RUN_PREFIX}}-J2-PJ-FR1-SC1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 0 U 2000",
        "POSE E 1000 N 0 U 2000",
        "BANG 0",
        "!!CE = !pjf",
        "NEW SCTN {{RUN_PREFIX}}-J2-PJ-FR1-SC2",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 0 U 0",
        "POSE E 0 N 0 U 2000",
        "BANG 0",
        "!!CE = !pjf",
        "NEW PNOD {{RUN_PREFIX}}-J2-PJ-FR1-PN4",
        "NPOS E 0 N 0 U 0",
        "NEW PJOI {{RUN_PREFIX}}-J2-PJ-FR1-PN4-PJ1",
        "SPRE {{CATA_STRU_PJOI_SPRE}}",
        "OPDI U",
        "CUTP U",
        "DESP 20 10 270 280 0 0",
        "!!CE = !pjf",
        "{{RUN_PREFIX}}-J2-PJ-FR1-SC2",
        "JOIS {{RUN_PREFIX}}-J2-PJ-FR1-PN4-PJ1",
        "{{RUN_PREFIX}}-J2-PJ-FR1-PN4-PJ1",
        "CREF {{RUN_PREFIX}}-J2-PJ-FR1-SC2",
        "!!CE = !pjf",
        "NEW SCTN {{RUN_PREFIX}}-J2-PJ-FR1-SC3",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 1000 N 0 U 0",
        "POSE E 1000 N 0 U 2000",
        "BANG 0",
        "!!CE = !pjf",
        "NEW PNOD {{RUN_PREFIX}}-J2-PJ-FR1-PN5",
        "NPOS E 1000 N 0 U 0",
        "NEW PJOI {{RUN_PREFIX}}-J2-PJ-FR1-PN5-PJ1",
        "SPRE {{CATA_STRU_PJOI_SPRE}}",
        "OPDI U",
        "CUTP U",
        "CUTB 0",
        "DESP 20 10 270 280 0 0",
        "!!CE = !pjf",
        "{{RUN_PREFIX}}-J2-PJ-FR1-SC3",
        "JOIS {{RUN_PREFIX}}-J2-PJ-FR1-PN5-PJ1",
        "{{RUN_PREFIX}}-J2-PJ-FR1-PN5-PJ1",
        "CREF {{RUN_PREFIX}}-J2-PJ-FR1-SC3",
        "SAVEWORK 'AIOS portable W3 joint2 setup: self-built J2-SJ/FX/FE/PJ'",
        "$P PORTABLE-SETUP-W3-JOINT2-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w3_joint2_loose_overlay() -> str:
    lines = [
        "-- Wave 3 joint2 cut-only loose PJOI overlay (appended after joint_setup_w3_joint2.mac)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-JOINT2-LOOSE-ALIVE",
        "{{RUN_PREFIX}}-JNT2-Z",
        "!zone = !!CE",
        "VAR !old COLLECT ALL STRU WITH (NAME EQ '{{RUN_PREFIX}}-J2-LJ') FOR CE",
        "DO !s VALUES !old",
        "  !!CE = !s.dbref()",
        "  DELETE STRU",
        "ENDDO",
        "!!CE = !zone",
        "NEW STRU {{RUN_PREFIX}}-J2-LJ",
        "POS E 12000 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-J2-LJ-FR1",
        "!ljf = !!CE",
        "NEW SCTN {{RUN_PREFIX}}-J2-LJ-FR1-SC1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 1000 N 0 U -220",
        "POSE E 1000 N 0 U 1800",
        "BANG -90",
        "!!CE = !ljf",
        "NEW PNOD {{RUN_PREFIX}}-J2-LJ-FR1-PN2",
        "NPOS E 1000 N 0 U -220",
        "NEW PJOI {{RUN_PREFIX}}-J2-LJ-FR1-PN2-PJ1",
        "SPRE {{CATA_STRU_PJOI_LOOSE_SPRE}}",
        "OPDI U",
        "CUTP U",
        "DESP 200 200",
        "!!CE = !ljf",
        "{{RUN_PREFIX}}-J2-LJ-FR1-SC1",
        "JOIS {{RUN_PREFIX}}-J2-LJ-FR1-PN2-PJ1",
        "{{RUN_PREFIX}}-J2-LJ-FR1-PN2-PJ1",
        "CREF {{RUN_PREFIX}}-J2-LJ-FR1-SC1",
        "!!CE = !ljf",
        "NEW SCTN {{RUN_PREFIX}}-J2-LJ-FR1-SC3",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 0 N 10.5 U -220",
        "POSE E 0 N 10.5 U 1800",
        "BANG 0",
        "!!CE = !ljf",
        "NEW PNOD {{RUN_PREFIX}}-J2-LJ-FR1-PN4",
        "NPOS E 0 N 10.5 U -220",
        "NEW PJOI {{RUN_PREFIX}}-J2-LJ-FR1-PN4-PJ1",
        "SPRE {{CATA_STRU_PJOI_LOOSE_SPRE}}",
        "OPDI U",
        "CUTP U",
        "DESP 200 200",
        "!!CE = !ljf",
        "{{RUN_PREFIX}}-J2-LJ-FR1-SC3",
        "JOIS {{RUN_PREFIX}}-J2-LJ-FR1-PN4-PJ1",
        "{{RUN_PREFIX}}-J2-LJ-FR1-PN4-PJ1",
        "CREF {{RUN_PREFIX}}-J2-LJ-FR1-SC3",
        "SAVEWORK 'AIOS portable W3 joint2 loose overlay: cut-only J2-LJ'",
        "$P PORTABLE-SETUP-W3-JOINT2-LOOSE-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w3_ida_p2_cmpf_overlay() -> str:
    lines = [
        "-- Wave 3 T5 CMPF/SBFI wall-hole overlay (appended after ida_gaps_setup_w1_p2.mac)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-T5-P2-ALIVE",
        "{{RUN_PREFIX}}-T5-P2-Z",
        "!z = !!CE",
        "VAR !old COLLECT ALL STRU WITH (NAME EQ '{{RUN_PREFIX}}-T5-CMPF-STRU') FOR CE",
        "DO !s VALUES !old",
        "  !!CE = !s.dbref()",
        "  DELETE STRU",
        "ENDDO",
        "!!CE = !z",
        "NEW STRU {{RUN_PREFIX}}-T5-CMPF-STRU",
        "POS E 176000 N 44000 U 0",
        "ORI Y IS N AND Z IS U",
        "NEW FRMW {{RUN_PREFIX}}-T5-CMPF-FR1",
        "NEW CWALL {{RUN_PREFIX}}-T5-CMPF-CW",
        "NEW GWALL {{RUN_PREFIX}}-T5-CMPF-GW1",
        "POS E 0 N 0 U 0",
        "ORI Y IS N AND Z IS U",
        "!gw = !!CE",
        "NEW PLOO {{RUN_PREFIX}}-T5-CMPF-GW1-PL1",
        "HEIG 3600",
        "NEW PAVE {{RUN_PREFIX}}-T5-CMPF-GW1-PL1-V1",
        "POS E 0 N 0 U 0",
        "NEW PAVE {{RUN_PREFIX}}-T5-CMPF-GW1-PL1-V2",
        "POS E 4000 N 0 U 0",
        "NEW PAVE {{RUN_PREFIX}}-T5-CMPF-GW1-PL1-V3",
        "POS E 4000 N 300 U 0",
        "NEW PAVE {{RUN_PREFIX}}-T5-CMPF-GW1-PL1-V4",
        "POS E 0 N 300 U 0",
        "!!CE = !gw",
        "NEW CMPF {{RUN_PREFIX}}-T5-CMPF-C1",
        "POS E 1500 N 150 U 0",
        "NEW SBFI {{RUN_PREFIX}}-T5-CMPF-C1-SB1",
        "SPRE {{CATA_STRU_SBFI_SPRE}}",
        "DESP 100 124 80 1000 2 40 40 2220 0 0",
        "DELP E 0 N 0 U 0",
        "SAVEWORK 'AIOS portable W3 T5 p2 overlay: self-built CWALL/GWALL/CMPF/SBFI'",
        "$P PORTABLE-SETUP-W3-T5-P2-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w3_ida_p6_stwall_overlay() -> str:
    lines = [
        "-- Wave 3 T5 P6 STWALL/FITT overlay (appended after ida_gaps_setup_w1_p6.mac)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-T5-P6-STWALL-ALIVE",
        "{{RUN_PREFIX}}-T5-P6-Z",
        "!z = !!CE",
        "VAR !old COLLECT ALL STRU WITH (NAME EQ '{{RUN_PREFIX}}-T5-P6-STW-ST') FOR CE",
        "DO !s VALUES !old",
        "  !!CE = !s.dbref()",
        "  DELETE STRU",
        "ENDDO",
        "!!CE = !z",
        "NEW STRU {{RUN_PREFIX}}-T5-P6-STW-ST",
        "Q REF",
        "Q NAME",
        "NEW FRMW {{RUN_PREFIX}}-T5-P6-STW-FR",
        "Q REF",
        "Q NAME",
        "NEW STWALL {{RUN_PREFIX}}-T5-P6-STW1",
        "SPRE {{CATA_STRU_PROF_SPRE}}",
        "POSS E 184000 N 64000 U 0",
        "POSE E 188000 N 64000 U 0",
        "Q REF",
        "Q NAME",
        "NEW FITT {{RUN_PREFIX}}-T5-P6-FITT1",
        "ZDIS 1200",
        "DELP E 0 N 0 U 0",
        "Q REF",
        "Q NAME",
        "Q ZDIS",
        "NEW TMPL {{RUN_PREFIX}}-T5-P6-FITT1-TM",
        "NEW NBOX {{RUN_PREFIX}}-T5-P6-FITT1-NB",
        "XLEN 500 YLEN 500 ZLEN 500",
        "POS E 0 N 0 U 0",
        "Q REF",
        "Q NAME",
        "SAVEWORK 'AIOS portable W3 T5 p6 stwall overlay: self-built STWALL(SPRE)/FITT/TMPL/NBOX'",
        "$P PORTABLE-SETUP-W3-T5-P6-STWALL-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def _build_w3_ida_p6_cofi_overlay() -> str:
    lines = [
        "-- Wave 3 T5 P6 CMPF/SBFI + peer PANE2/COFI1 & PANE3/COFI2 overlay (appended after ida_gaps_setup_w1_p6.mac)",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P PORTABLE-SETUP-W3-T5-P6-COFI-ALIVE",
        "{{RUN_PREFIX}}-T5-P6-FLR1",
        "!flr1 = !!CE",
        "VAR !oldCmpf COLLECT ALL CMPF WITH (NAME EQ '{{RUN_PREFIX}}-T5-P6-CMPF1') FOR CE",
        "DO !c VALUES !oldCmpf",
        "  !!CE = !c.dbref()",
        "  DELETE CMPF",
        "ENDDO",
        "{{RUN_PREFIX}}-T5-P6-Z",
        "!z = !!CE",
        "VAR !oldPn COLLECT ALL STRU WITH (NAME EQ '{{RUN_PREFIX}}-T5-P6-PN-ST') FOR CE",
        "DO !s VALUES !oldPn",
        "  !!CE = !s.dbref()",
        "  DELETE STRU",
        "ENDDO",
        "!!CE = !flr1",
        "NEW CMPF {{RUN_PREFIX}}-T5-P6-CMPF1",
        "POS E 2500 N 1500 U 0",
        "DESP 500 500 250",
        "Q REF",
        "Q NAME",
        "Q TYPE",
        "!cmpf1 = !!CE",
        "NEW SBFI {{RUN_PREFIX}}-T5-P6-CMPF1-SB1",
        "SPRE {{CATA_STRU_SBFI_SPRE}}",
        "DESP 100 124 12 400 100 100 1200 0 0 0",
        "DELP E 0 N 0 U 0",
        "Q REF",
        "Q NAME",
        "!!CE = !z",
        "NEW STRU {{RUN_PREFIX}}-T5-P6-PN-ST",
        "POS E 179500 N 64500 U 0",
        "Q REF",
        "Q NAME",
        "NEW FRMW {{RUN_PREFIX}}-T5-P6-PN-FR",
        "!pnfr = !!CE",
        "Q REF",
        "Q NAME",
        "NEW PANE {{RUN_PREFIX}}-T5-P6-PANE2",
        "POS E 0 N 0 U -200",
        "ORI Y IS N AND Z IS U",
        "Q REF",
        "Q NAME",
        "!pane2 = !!CE",
        "NEW PLOO",
        "HEIG 150",
        "NEW PAVE",
        "POS E 0 N 0 U 0",
        "NEW PAVE",
        "POS E 2000 N 0 U 0",
        "NEW PAVE",
        "POS E 2000 N 2000 U 0",
        "NEW PAVE",
        "POS E 0 N 2000 U 0",
        "!!CE = !pane2",
        "NEW COFI {{RUN_PREFIX}}-T5-P6-COFI1",
        "PFRE $!cmpf1",
        "Q REF",
        "Q NAME",
        "Q PFRE",
        "!!CE = !pnfr",
        "NEW PANE {{RUN_PREFIX}}-T5-P6-PANE3",
        "POS E 0 N 0 U -450",
        "ORI Y IS N AND Z IS U",
        "Q REF",
        "Q NAME",
        "!pane3 = !!CE",
        "NEW PLOO",
        "HEIG 150",
        "NEW PAVE",
        "POS E 0 N 0 U 0",
        "NEW PAVE",
        "POS E 2000 N 0 U 0",
        "NEW PAVE",
        "POS E 2000 N 2000 U 0",
        "NEW PAVE",
        "POS E 0 N 2000 U 0",
        "!!CE = !pane3",
        "NEW COFI {{RUN_PREFIX}}-T5-P6-COFI2",
        "PFRE $!cmpf1",
        "Q REF",
        "Q NAME",
        "Q PFRE",
        "!!CE = !cmpf1",
        "CFRA {{RUN_PREFIX}}-T5-P6-COFI1 {{RUN_PREFIX}}-T5-P6-COFI2",
        "Q CFRA",
        "SAVEWORK 'AIOS portable W3 T5 p6 cofi overlay: CMPF/SBFI -> PANE2/COFI1 + PANE3/COFI2'",
        "$P PORTABLE-SETUP-W3-T5-P6-COFI-DONE",
        "ALPHA LOG END",
    ]
    return "\n".join(lines) + "\n"


def transform_macro_text(
    legacy_rel: str,
    text: str,
    *,
    is_setup: bool = False,
    setup_site_exact: str | None = None,
    allow_multi_save: bool = False,
    rewrite_uda_text: bool = False,
) -> str:
    norm = text.replace("\r\n", "\n").lstrip("\ufeff")
    rel_norm = legacy_rel.replace("\\", "/")
    if rel_norm in ("create/bran_copy_restore.mac", "connect/bran_del_member_restore.mac"):
        norm = _replace_section(
            rel_norm,
            norm,
            "NEW BRAN /AIOS-SUITE-BRAN-S",
            "SAVEWORK ",
            _build_portable_bran_lines("{{RUN_PREFIX}}-BRAN-S", hpos="E 0 N 0 U 0", tpos="E 10000 N 0 U 0", member_count=9),
        )
    elif rel_norm == "ident/unit_recreate_bran_apply.mac":
        norm = _replace_section(
            rel_norm,
            norm,
            "NEW BRAN /AIOS-SUITE-T3-BRAN-R",
            "SAVEWORK ",
            _build_portable_bran_lines("{{RUN_PREFIX}}-T3-BRAN-R", hpos="E 100000 N 40000 U 6000", tpos="E 110000 N 40000 U 6000", member_count=9, m2_type="BEND")
            + ["{{RUN_PREFIX}}-T3-PIPE", "Q MEMB"],
        )
    elif rel_norm == "ident/unit_recreate_changed_apply.mac":
        norm = _replace_section(
            rel_norm,
            norm,
            "NEW BRAN /AIOS-SUITE-T3-BRAN-R",
            "VAR !m2 COLLECT ",
            _build_portable_bran_lines("{{RUN_PREFIX}}-T3-BRAN-R", hpos="E 100000 N 40000 U 6000", tpos="E 110000 N 40000 U 6000", member_count=9, m2_type="BEND"),
        )
    elif rel_norm in ("refs/target_recreate.mac", "refs/target_rebuild_reconnect.mac"):
        norm = _replace_section(
            rel_norm,
            norm,
            "NEW BRAN /AIOS-SUITE-T3-BRAN-R",
            "HREF /AIOS-SUITE-T3-NOZZ-1",
            _build_portable_bran_lines("{{RUN_PREFIX}}-T3-BRAN-R", hpos="E 100000 N 40000 U 6000", tpos="E 110000 N 40000 U 6000", member_count=9, m2_type="BEND")[:-1],
        )
    elif rel_norm == "ida_gaps/fixing_prune_restore.mac":
        norm = _replace_section(
            rel_norm,
            norm,
            "NEW STRU /AIOS-SUITE-T5-PRUNE",
            "/AIOS-SUITE-T5-PRUNE-FR1-GE2-JL1-PL1-FI1",
            _build_w3_gensec_fixing_stru_lines("{{RUN_PREFIX}}-T5-PRUNE", "E 156000 N 44000 U 0", fixing_name="{{RUN_PREFIX}}-T5-PR-FI1"),
        ).replace("from /SUPPORT/FRAMES/BS/CT01/4", "self-built")
    raw_lines = norm.splitlines()
    out_lines: list[str] = []
    localize_wrt = rel_norm in LOCALIZE_WRT_FILES

    for idx, raw in enumerate(raw_lines):
        if rewrite_uda_text and not raw.lstrip().startswith("--") and ":WEIGHT" in raw.upper():
            continue
        if rel_norm == "create/bran_copy_restore.mac" and raw.strip() == "VAR !t COLLECT ALL BRAN WITH (NAME EQ '/AIOS-SUITE-BRAN-NEW')":
            out_lines.append("{{RUN_PREFIX}}-PIPE-P")
            out_lines.append("VAR !t COLLECT ALL BRAN WITH (NAME EQ '{{RUN_PREFIX}}-BRAN-NEW') FOR CE")
            continue
        if rel_norm == "connect/bran_add_member_restore.mac" and raw.strip() == "VAR !f COLLECT ALL FTUB WITH (NAME EQ '/AIOS-SUITE-FTUB-NEW')":
            out_lines.append("{{RUN_PREFIX}}-BRAN-S")
            out_lines.append("VAR !f COLLECT ALL FTUB WITH (NAME EQ '{{RUN_PREFIX}}-FTUB-NEW') FOR CE")
            continue
        if rel_norm == "pipeconn/setup_t1_8000.mac" and raw.strip() == "TBOR 50":
            out_lines.append("!hb = !!CE.HBOR")
            out_lines.append("TBOR $!hb")
            continue
        w3_pre = _rewrite_w3_line(rel_norm, raw, raw)
        if w3_pre is None:
            continue
        for pre_line in w3_pre:
            line = pre_line.replace("/Copy-of-AIOS-SUITE-", "/Copy-of-{{RUN_PREFIX_STEM}}-")
            if rel_norm.startswith("ida_gaps/") and not raw.lstrip().startswith("--"):
                line = (
                    line.replace("/AIOS-SUITE-T5-GENSEC-FR1-GE2-JL1-PL1-FI1", "{{RUN_PREFIX}}-T5-GN-FI1")
                    .replace("/AIOS-SUITE-T5-PRUNE-FR1-GE2-JL1-PL1-FI1", "{{RUN_PREFIX}}-T5-PR-FI1")
                )
            line = line.replace("/AIOS-SUITE-", "{{RUN_PREFIX}}-")
            line = line.replace("/aios-suite-", "{{RUN_PREFIX_LOWER}}-")
            if rel_norm == "pipe/bran_hpos_apply.mac" and not raw.lstrip().startswith("--"):
                line = line.replace("HPOS E 8551 N 14060 U 3100 WRT /*", "HPOS E 0 N 0 U 200")
            elif rel_norm == "pipe/bran_hpos_restore.mac" and not raw.lstrip().startswith("--"):
                line = line.replace("HPOS E 8551 N 14060 U 2900 WRT /*", "HPOS E 0 N 0 U 0")
            elif rel_norm in ("pipe/spre_swap_apply.mac", "ident/unit_recreate_changed_apply.mac") and not raw.lstrip().startswith("--"):
                line = line.replace("=13244/108852", "{{CATA_ELBO_SPRE_2}}")
            elif rel_norm in ("pipe/spre_swap_restore.mac", "pipe/spre_same_apply.mac", "pipe/spre_same_restore.mac", "ident/unit_recreate_changed_restore.mac") and not raw.lstrip().startswith("--"):
                line = line.replace("=13244/108844", "{{CATA_ELBO_SPRE}}")
            elif rel_norm == "ida_gaps/qualified_spre_clear_restore.mac" and not raw.lstrip().startswith("--"):
                line = line.replace("/ACP1000-Trough/ACP1000-TBR:50", "{{CATA_ELBO_SPRE}}")
            elif rel_norm == "ida_gaps/cmpf_sbfi_desp_apply.mac" and not raw.lstrip().startswith("--"):
                line = line.replace("DESP 100 300 12 1400 0 0 1400 2220 0 0", "DESP 100 300 80 1400 2 40 40 2220 0 0")
            elif rel_norm == "ida_gaps/cmpf_sbfi_desp_restore.mac" and not raw.lstrip().startswith("--"):
                line = line.replace("DESP 100 124 12 1000 0 0 1400 2220 0 0", "DESP 100 124 80 1000 2 40 40 2220 0 0")
            elif rel_norm == "joint/aps_pjoi_desp_apply.mac" and not raw.lstrip().startswith("--"):
                line = line.replace("DESP 0 20 270 280 0 0", "DESP 40 20 270 280 0 0")
            elif rel_norm == "joint/aps_pjoi_desp_restore.mac" and not raw.lstrip().startswith("--"):
                line = line.replace("DESP 0 10 270 280 0 0", "DESP 20 10 270 280 0 0")
            elif rel_norm in ("meta/uda_member_apply.mac", "meta/uda_member_restore.mac") and not raw.lstrip().startswith("--"):
                line = line.replace(":MDSComment", "{{UDA_BEND_NAME}}")
            elif rel_norm in ("meta/uda_zone_1_set.mac", "meta/uda_zone_2_unset.mac", "meta/uda_zone_3_reset.mac", "meta/uda_zone_restore.mac") and not raw.lstrip().startswith("--"):
                line = line.replace(":G_ICS", "{{UDA_ZONE_NAME}}").replace(":FABTARGET", "{{UDA_ZONE_NAME_2}}")
            elif rel_norm == "pipeconn/setup_t1_8000.mac" and not raw.lstrip().startswith("--"):
                line = line.replace("=13246/396437", "{{CATA_NOZZ_CATR}}").replace("=13245/846025", "{{CATA_NOZZ_PSPE}}")
            if rewrite_uda_text and not raw.lstrip().startswith("--"):
                line = line.replace(":EQNA", "{{UDA_EQUI_NAME}}")
            if "{{WORLD_ANCHOR}}" in line:
                line = line.replace("{{WORLD_ANCHOR}}", "={{WORLD_REFNO}}")
            if rel_norm == "pipeline/setup_t4_7998.mac":
                line = line.replace("=16190/0", "={{WORLD_REFNO}}")
                line = line.replace("MATCHWILD(NAME,'{{RUN_PREFIX}}-T4*')", "NAME EQ '{{RUN_PREFIX}}-T4-X'")
            elif rel_norm == "pipeline/setup_t4_8000.mac":
                line = line.replace("MATCHWILD(NAME,'{{RUN_PREFIX}}-T4*')", "NAME EQ '{{RUN_PREFIX}}-T4'")
            if setup_site_exact is not None:
                line = re.sub(
                    r"MATCHWILD\(NAME,'\{\{RUN_PREFIX\}\}-[^']*\*'\)",
                    f"NAME EQ '{setup_site_exact}'",
                    line,
                )

            stripped = line.strip()

            if stripped.startswith("$P SUITE-"):
                line = line.replace("$P SUITE-", "$P PORTABLE-CASE-", 1)
            if stripped.startswith("--"):
                line = _sanitize_comment_line(line)

            if localize_wrt and not stripped.startswith("--"):
                upper = stripped.upper()
                if (upper.startswith("POS ") or upper.startswith("ORI ")) and upper.endswith(" WRT /*"):
                    line = re.sub(r"\s+WRT\s+/\*\s*$", "", line, flags=re.IGNORECASE)

            out_lines.append(line)

        if is_setup and stripped.upper().startswith("NEW SITE {{RUN_PREFIX}}-"):
            next_code = ""
            for nxt in raw_lines[idx + 1 :]:
                s_nxt = nxt.strip()
                if s_nxt and not s_nxt.startswith("--"):
                    next_code = s_nxt.upper()
                    break
            if not next_code.startswith("POS "):
                out_lines.append("POS {{SITE_ORIGIN}}")

    result = "\n".join(out_lines) + "\n"
    _validate_portable_macro(legacy_rel, result, allow_multi_save=allow_multi_save)
    return result


def _validate_portable_macro(label: str, text: str, *, allow_multi_save: bool = False) -> None:
    if "/AIOS-SUITE-" in text.upper():
        raise ValueError(f"{label}: leftover /AIOS-SUITE- reference")
    if "{{WORLD_ANCHOR}}" in text:
        raise ValueError(f"{label}: forbidden {{{{WORLD_ANCHOR}}}}")

    saveworks = 0
    log_opens = 0
    log_closes = 0
    alive: list[str] = []
    done: list[str] = []

    for lineno, raw in enumerate(text.splitlines(), 1):
        s = raw.strip()
        if not s or s.startswith("--"):
            continue
        u = s.upper()
        if u.startswith("ALPHA LOG ") and not u.startswith("ALPHA LOG END"):
            log_opens += 1
        elif u == "ALPHA LOG END":
            log_closes += 1
        if "SAVEWORK" in u:
            saveworks += 1
        if u in ("QUIT", "FINISH") or u.startswith("QUIT ") or u.startswith("FINISH "):
            raise ValueError(f"{label}:{lineno}: forbidden session exit {s!r}")
        if s.startswith("$P "):
            tok = s[3:].strip().split()[0]
            if tok.endswith("-ALIVE"):
                alive.append(tok[:-6])
            elif tok.endswith("-DONE"):
                done.append(tok[:-5])
        for m in HARDCODED_REFNO_RE.finditer(s):
            if m.group(2) != "0" or m.group(3) != "0":
                raise ValueError(f"{label}:{lineno}: hardcoded refno {m.group(1)}")
        rendered_len_check = (
            s.replace("{{RUN_PREFIX}}", "/AIOS-PT-20261205123456")
            .replace("{{RUN_PREFIX_LOWER}}", "/aios-pt-20261205123456")
            .replace("{{RUN_PREFIX_STEM}}", "AIOS-PT-20261205123456")
        )
        for nm_m in re.finditer(r"(/AIOS-PT-[A-Za-z0-9_./:-]+)", rendered_len_check):
            tok_name = nm_m.group(1)
            if not tok_name.endswith("*") and len(tok_name) > 50:
                raise ValueError(f"{label}:{lineno}: element name exceeds E3D 50-char limit ({len(tok_name)}): {tok_name}")
        if u.startswith("COPY "):
            parts = s.split()
            target = parts[1] if len(parts) > 1 else ""
            if target.startswith("/") and not (
                target.startswith("{{RUN_PREFIX}}")
                or target.startswith("/Copy-of-{{RUN_PREFIX_STEM}}-")
            ):
                raise ValueError(f"{label}:{lineno}: production COPY {target!r}")

    if log_opens != 1 or log_closes != 1:
        raise ValueError(f"{label}: ALPHA LOG bookends invalid (open={log_opens}, close={log_closes})")
    expected_saves = 2 if allow_multi_save else 1
    if saveworks != expected_saves:
        raise ValueError(f"{label}: expected {expected_saves} SAVEWORK, found {saveworks}")
    if not alive or alive != done:
        raise ValueError(f"{label}: mismatched ALIVE/DONE sentinels (alive={alive}, done={done})")


def build_migration() -> tuple[dict[str, str], dict[str, Any]]:
    main = json.loads((SUITE_DIR / "suite-manifest.json").read_text(encoding="utf-8"))
    chains_by_id = {c["id"]: c["legs"] for c in main.get("chains", [])}

    generated_files: dict[str, str] = {}
    portable_cases: list[dict[str, Any]] = []

    t6_nk = json.loads((SUITE_DIR / "manifest.d" / "T6-name-keyed.json").read_text(encoding="utf-8"))
    t4_pipe = json.loads((SUITE_DIR / "manifest.d" / "T4-pipeline.json").read_text(encoding="utf-8"))
    t5_p1 = json.loads((SUITE_DIR / "manifest.d" / "T5-ida-gaps.json").read_text(encoding="utf-8"))
    t5_p2 = json.loads((SUITE_DIR / "manifest.d" / "T5-ida-gaps2.json").read_text(encoding="utf-8"))
    t5_p3 = json.loads((SUITE_DIR / "manifest.d" / "T5-ida-gaps3.json").read_text(encoding="utf-8"))
    t5_p4 = json.loads((SUITE_DIR / "manifest.d" / "T5-ida-gaps4.json").read_text(encoding="utf-8"))
    t5_p5 = json.loads((SUITE_DIR / "manifest.d" / "T5-ida-gaps5.json").read_text(encoding="utf-8"))
    t5_p6 = json.loads((SUITE_DIR / "manifest.d" / "T5-ida-gaps6.json").read_text(encoding="utf-8"))
    t7_stress = json.loads((SUITE_DIR / "manifest.d" / "T7-stress.json").read_text(encoding="utf-8"))
    t3_docs = [
        json.loads((SUITE_DIR / "manifest.d" / fn).read_text(encoding="utf-8"))
        for fn in (
            "T3-unnamed.json",
            "T3-window.json",
            "T3-window2.json",
            "T3-ident.json",
            "T3-ident2.json",
            "T3-meta.json",
            "T3-refs.json",
        )
    ]
    t1_pipeconn = json.loads((SUITE_DIR / "manifest.d" / "T1-pipeconn.json").read_text(encoding="utf-8"))
    t1_cable = json.loads((SUITE_DIR / "manifest.d" / "T1-cable.json").read_text(encoding="utf-8"))
    t1_support = json.loads((SUITE_DIR / "manifest.d" / "T1-support.json").read_text(encoding="utf-8"))
    t2_pjoi = json.loads((SUITE_DIR / "manifest.d" / "T2-pjoi.json").read_text(encoding="utf-8"))
    t2_pjoi_aps = json.loads((SUITE_DIR / "manifest.d" / "T2-pjoi-aps.json").read_text(encoding="utf-8"))
    t2_joint2 = json.loads((SUITE_DIR / "manifest.d" / "T2-joint2.json").read_text(encoding="utf-8"))
    for doc in [*t3_docs, t1_pipeconn, t1_cable, t1_support, t2_pjoi, t2_pjoi_aps, t2_joint2]:
        for ch in doc.get("chains", []):
            chains_by_id[ch["id"]] = ch["legs"]

    # Pre-generate Wave 1 zero-catalogue, zero-UDA stripped T3 setup + additive UDA overlay.
    t3_setup_raw = (SUITE_DIR / "ident" / "setup_t3.mac").read_text(encoding="utf-8")
    t3_core_raw = _strip_section(
        "ident/setup_t3.mac (uda)",
        t3_setup_raw,
        "-- 两个自定义属性（UDA）也给基线值",
        "NEW BOX XLEN 500 YLEN 300 ZLEN 300",
    )
    t3_core_raw = _strip_section(
        "ident/setup_t3.mac (pipe)",
        t3_core_raw,
        "-- PIPE + BRAN-R",
        "NEW EQUIPMENT /AIOS-SUITE-T3-EQ-NZ",
    )
    eq_nz_anchor = "NEW EQUIPMENT /AIOS-SUITE-T3-EQ-NZ"
    if t3_core_raw.count(eq_nz_anchor) != 1:
        raise ValueError("ident/setup_t3.mac: expected unique NEW EQUIPMENT /AIOS-SUITE-T3-EQ-NZ anchor")
    t3_core_raw = t3_core_raw.replace(eq_nz_anchor, f"/AIOS-SUITE-T3-EQ-CP\n{eq_nz_anchor}", 1)
    s2_pos_anchor = "POS E 0 N 2000 U 0"
    if t3_core_raw.count(s2_pos_anchor) != 1:
        raise ValueError("ident/setup_t3.mac: expected unique POS E 0 N 2000 U 0 anchor for T3-S2")
    t3_core_raw = t3_core_raw.replace(s2_pos_anchor, "POS {{SITE_ORIGIN}}\nBY N 2000", 1)
    generated_files["portable/cases/ident_setup_t3_core.mac"] = transform_macro_text(
        "ident/setup_t3.mac",
        t3_core_raw,
        is_setup=True,
    )
    t3_uda_raw = "\n".join([
        "-- T3 UDA 条件补丁（requires: uda_text）：在 ident_setup_t3_core.mac 之后执行",
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        "$P SUITE-T3-SETUP-UDA-ALIVE",
        "/AIOS-SUITE-T3-EQ-CP",
        "Q REF",
        "Q NAME",
        ":EQNA 'AIOS T3 eqna base'",
        "Q :EQNA",
        "Q UDASET",
        "SAVEWORK 'AIOS portable T3 setup UDA: EQ-CP {{UDA_EQUI_NAME}} baseline'",
        "$P SUITE-T3-SETUP-UDA-DONE",
        "ALPHA LOG END",
    ]) + "\n"
    generated_files["portable/cases/ident_setup_t3_uda.mac"] = transform_macro_text(
        "ident/setup_t3_uda.mac",
        t3_uda_raw,
        rewrite_uda_text=True,
    )

    # Pre-generate Wave 1 zero-catalogue stripped T5 setups (deterministic _strip_section).
    w1_p1_setup_text = _strip_section(
        "ida_gaps/setup.mac",
        (SUITE_DIR / "ida_gaps" / "setup.mac").read_text(encoding="utf-8"),
        "-- 2. 支管成员纯重排靶子",
        "-- 7. CT-A2 属性测试靶子",
    )
    generated_files["portable/cases/ida_gaps_setup_w1_p1.mac"] = transform_macro_text(
        "ida_gaps/setup.mac",
        w1_p1_setup_text,
        is_setup=True,
        setup_site_exact="{{RUN_PREFIX}}-T5-IDA",
    )

    w1_p2_setup_text = _strip_section(
        "ida_gaps/setup_p2.mac",
        (SUITE_DIR / "ida_gaps" / "setup_p2.mac").read_text(encoding="utf-8"),
        "-- 3. 真实 CWALL",
        "SAVEWORK ",
    )
    generated_files["portable/cases/ida_gaps_setup_w1_p2.mac"] = transform_macro_text(
        "ida_gaps/setup_p2.mac",
        w1_p2_setup_text,
        is_setup=True,
        setup_site_exact="{{RUN_PREFIX}}-T5-P2",
    )

    w1_p3_setup_text = _strip_section(
        "ida_gaps/setup_p3.mac",
        (SUITE_DIR / "ida_gaps" / "setup_p3.mac").read_text(encoding="utf-8"),
        "-- 5. 带限定词 SPRE",
        "SAVEWORK ",
    )
    generated_files["portable/cases/ida_gaps_setup_w1_p3.mac"] = transform_macro_text(
        "ida_gaps/setup_p3.mac",
        w1_p3_setup_text,
        is_setup=True,
        setup_site_exact="{{RUN_PREFIX}}-T5-P3",
    )

    generated_files["portable/cases/pipe_setup_w2_8000.mac"] = _build_w2_pipe_setup_8000()
    _validate_portable_macro("portable/cases/pipe_setup_w2_8000.mac", generated_files["portable/cases/pipe_setup_w2_8000.mac"])
    generated_files["portable/cases/ida_gaps_setup_w2_p1.mac"] = _build_w2_ida_p1_pipe_overlay()
    _validate_portable_macro("portable/cases/ida_gaps_setup_w2_p1.mac", generated_files["portable/cases/ida_gaps_setup_w2_p1.mac"])
    generated_files["portable/cases/ida_gaps_setup_w2_p3.mac"] = _build_w2_ida_p3_pipe_overlay()
    _validate_portable_macro("portable/cases/ida_gaps_setup_w2_p3.mac", generated_files["portable/cases/ida_gaps_setup_w2_p3.mac"])
    generated_files["portable/cases/ident_setup_t3_pipe.mac"] = _build_w2_t3_pipe_overlay()
    _validate_portable_macro("portable/cases/ident_setup_t3_pipe.mac", generated_files["portable/cases/ident_setup_t3_pipe.mac"])
    generated_files["portable/cases/pipeconn_setup_t1_8000.mac"] = transform_macro_text(
        "pipeconn/setup_t1_8000.mac",
        (SUITE_DIR / "pipeconn" / "setup_t1_8000.mac").read_text(encoding="utf-8"),
        is_setup=True,
        setup_site_exact="{{RUN_PREFIX}}-T1-8000",
    )
    generated_files["portable/cases/cable_setup_w3.mac"] = _build_w3_cable_setup()
    _validate_portable_macro("portable/cases/cable_setup_w3.mac", generated_files["portable/cases/cable_setup_w3.mac"])
    generated_files["portable/cases/support_setup_w3.mac"] = _build_w3_support_setup()
    _validate_portable_macro("portable/cases/support_setup_w3.mac", generated_files["portable/cases/support_setup_w3.mac"])
    generated_files["portable/cases/joint_setup_w3_pjoi.mac"] = _build_w3_pjoi_setup()
    _validate_portable_macro("portable/cases/joint_setup_w3_pjoi.mac", generated_files["portable/cases/joint_setup_w3_pjoi.mac"])
    generated_files["portable/cases/joint_setup_w3_pjoi_aps_cut.mac"] = _build_w3_pjoi_aps_cut_overlay()
    _validate_portable_macro("portable/cases/joint_setup_w3_pjoi_aps_cut.mac", generated_files["portable/cases/joint_setup_w3_pjoi_aps_cut.mac"])
    generated_files["portable/cases/joint_setup_w3_pjoi_free.mac"] = _build_w3_pjoi_free_overlay()
    _validate_portable_macro("portable/cases/joint_setup_w3_pjoi_free.mac", generated_files["portable/cases/joint_setup_w3_pjoi_free.mac"])
    generated_files["portable/cases/ida_gaps_setup_w3_p1.mac"] = _build_w3_ida_p1_stru_overlay()
    _validate_portable_macro("portable/cases/ida_gaps_setup_w3_p1.mac", generated_files["portable/cases/ida_gaps_setup_w3_p1.mac"])
    generated_files["portable/cases/ida_gaps_setup_w3_p1_cut.mac"] = _build_w3_ida_p1_cut_overlay()
    _validate_portable_macro("portable/cases/ida_gaps_setup_w3_p1_cut.mac", generated_files["portable/cases/ida_gaps_setup_w3_p1_cut.mac"])
    generated_files["portable/cases/ida_gaps_setup_w3_p2.mac"] = _build_w3_ida_p2_cmpf_overlay()
    _validate_portable_macro("portable/cases/ida_gaps_setup_w3_p2.mac", generated_files["portable/cases/ida_gaps_setup_w3_p2.mac"])
    w1_p6_setup_text = _strip_section(
        "ida_gaps/setup_p6.mac",
        (SUITE_DIR / "ida_gaps" / "setup_p6.mac").read_text(encoding="utf-8"),
        "-- 3b. CMPF -> SBFI",
        "-- 5. STRU -> FRMW -> FIXING",
    )
    generated_files["portable/cases/ida_gaps_setup_w1_p6.mac"] = transform_macro_text(
        "ida_gaps/setup_p6.mac",
        w1_p6_setup_text,
        is_setup=True,
    )
    generated_files["portable/cases/ida_gaps_setup_w3_p6_stwall.mac"] = _build_w3_ida_p6_stwall_overlay()
    _validate_portable_macro("portable/cases/ida_gaps_setup_w3_p6_stwall.mac", generated_files["portable/cases/ida_gaps_setup_w3_p6_stwall.mac"])
    generated_files["portable/cases/ida_gaps_setup_w3_p6_cofi.mac"] = _build_w3_ida_p6_cofi_overlay()
    _validate_portable_macro("portable/cases/ida_gaps_setup_w3_p6_cofi.mac", generated_files["portable/cases/ida_gaps_setup_w3_p6_cofi.mac"])
    generated_files["portable/cases/joint_setup_w3_joint2.mac"] = _build_w3_joint2_setup()
    _validate_portable_macro("portable/cases/joint_setup_w3_joint2.mac", generated_files["portable/cases/joint_setup_w3_joint2.mac"])
    generated_files["portable/cases/joint_setup_w3_joint2_loose.mac"] = _build_w3_joint2_loose_overlay()
    _validate_portable_macro("portable/cases/joint_setup_w3_joint2_loose.mac", generated_files["portable/cases/joint_setup_w3_joint2_loose.mac"])
    generated_files["portable/cases/w4_dual_db_setup_base.mac"] = _build_w4_dual_db_base_setup()
    _validate_portable_macro("portable/cases/w4_dual_db_setup_base.mac", generated_files["portable/cases/w4_dual_db_setup_base.mac"])
    generated_files["portable/cases/w4_dual_db_setup_supp.mac"] = _build_w4_dual_db_supp_setup()
    _validate_portable_macro("portable/cases/w4_dual_db_setup_supp.mac", generated_files["portable/cases/w4_dual_db_setup_supp.mac"])

    w1_t4_7998_ids = {"S1-small-create-ctl", "W10-bulk-create-degraded"}
    w1_t4_8000_ids = {"W3-claim-unclaim-save", "W3-claim-kept"}
    w1_p1_ids = {"A2-gtyp-attr-change", "A12-attr-rule-set"}
    w1_p2_ids = {"D2-pohe-move", "D2-pohe-vertex-move"}
    w1_p3_ids = {
        "D2-pltfrm-move",
        "D2-polyhe-move",
        "D9-cwbran-rpath-move",
        "D10-zone-move-cable-posref",
        "A7-reflist-routnd-change",
    }
    w1_p4_ids = {"A3-bpfitt-bfori-change", "D2-strtwr-move", "D2-aidgro-move", "D2-handra-move"}
    w1_p5_ids = {
        "A13-grou-secondary-list",
        "A13-gpset-gpitem-secondary",
        "A13-gpitem-gpref-vs-sitem",
        "D2-flrcov-move",
        "D2-flrlay-thk-change",
        "D2-wlopen-move",
        "D2-bpopen-move",
    }
    w1_p6_ids = {
        "S6-flrcov-reorder",
        "D2-aidarc-aidcir-move",
        "D3-floor-cmpf-move",
        "D7-fixing-child-auto-prune",
    }

    source_entries: list[tuple[str, dict[str, Any], str | list[str] | None, str | None]] = []
    for c in main["cases"]:
        cid = c["id"]
        if cid in W4_MAIN_DUAL_IDS:
            source_entries.append((
                "w4-dual-db",
                c,
                "portable/cases/w4_dual_db_setup_base.mac@both",
                ["{{RUN_PREFIX}}-W4-DB1", "{{RUN_PREFIX}}-W4-DB2"],
            ))
        elif cid in W2_MAIN_PIPE_IDS:
            source_entries.append(("w2-pipe-core", c, "portable/cases/pipe_setup_w2_8000.mac", None))
        else:
            source_entries.append((("2b" if cid in BATCH_2B_IDS else "2a"), c, None, None))
    source_entries.extend(("3a-nk", c, None, None) for c in t6_nk["cases"])
    for doc in t3_docs:
        for c in doc["cases"]:
            if c["id"] in W1_T3_CORE_IDS:
                source_entries.append((
                    "w1-t3-core",
                    c,
                    "portable/cases/ident_setup_t3_core.mac",
                    "{{RUN_PREFIX}}-T3",
                ))
            elif c["id"] in W1_T3_UDA_IDS:
                source_entries.append((
                    "w1-t3-uda",
                    c,
                    [
                        "portable/cases/ident_setup_t3_core.mac",
                        "portable/cases/ident_setup_t3_uda.mac",
                    ],
                    "{{RUN_PREFIX}}-T3",
                ))
            elif c["id"] in W2_T3_PIPE_IDS:
                source_entries.append((
                    "w2-t3-pipe",
                    c,
                    [
                        "portable/cases/ident_setup_t3_core.mac",
                        "portable/cases/ident_setup_t3_pipe.mac",
                    ],
                    "{{RUN_PREFIX}}-T3",
                ))
            elif c["id"] in W2_T3_UDA_IDS:
                source_entries.append((
                    "w2-t3-uda",
                    c,
                    [
                        "portable/cases/ident_setup_t3_core.mac",
                        "portable/cases/ident_setup_t3_pipe.mac",
                    ],
                    "{{RUN_PREFIX}}-T3",
                ))
    for c in t1_pipeconn["cases"]:
        if c["id"] in W2_PIPECONN_IDS:
            source_entries.append((
                "w2-pipeconn",
                c,
                "portable/cases/pipeconn_setup_t1_8000.mac",
                "{{RUN_PREFIX}}-T1-8000",
            ))
    for c in t1_cable["cases"]:
        if c["id"] in W3_CABLE_IDS:
            source_entries.append((
                "w3-cable",
                c,
                "portable/cases/cable_setup_w3.mac",
                "{{RUN_PREFIX}}-W3-CABLE",
            ))
    for c in t1_support["cases"]:
        if c["id"] in W4_SUPPORT_DUAL_IDS:
            source_entries.append((
                "w4-dual-db",
                c,
                "portable/cases/w4_dual_db_setup_supp.mac@both",
                ["{{RUN_PREFIX}}-W4-SP-P", "{{RUN_PREFIX}}-W4-SP-S"],
            ))
        else:
            source_entries.append((
                "w3-support",
                c,
                "portable/cases/support_setup_w3.mac",
                "{{RUN_PREFIX}}-W3-SUPP",
            ))
    for doc in (t2_pjoi, t2_pjoi_aps):
        for c in doc["cases"]:
            if c["id"] in W3_PJOI_CUT_IDS:
                pj_setup: str | list[str] = [
                    "portable/cases/joint_setup_w3_pjoi.mac",
                    "portable/cases/joint_setup_w3_pjoi_aps_cut.mac",
                ]
            elif c["id"] in W3_PJOI_FREE_IDS:
                pj_setup = [
                    "portable/cases/joint_setup_w3_pjoi.mac",
                    "portable/cases/joint_setup_w3_pjoi_free.mac",
                ]
            else:
                pj_setup = "portable/cases/joint_setup_w3_pjoi.mac"
            source_entries.append((
                "w3-pjoi",
                c,
                pj_setup,
                "{{RUN_PREFIX}}-T2-PJOI",
            ))
    for c in t2_joint2["cases"]:
        j2_setup: str | list[str] = (
            [
                "portable/cases/joint_setup_w3_joint2.mac",
                "portable/cases/joint_setup_w3_joint2_loose.mac",
            ]
            if c["id"] in ("D5-loosejoint-desp", "D5-loosejoint-mixed", "D5-loosejoint-pnod")
            else "portable/cases/joint_setup_w3_joint2.mac"
        )
        source_entries.append((
            "w3-joint2",
            c,
            j2_setup,
            "{{RUN_PREFIX}}-JNT2",
        ))
    for c in t4_pipe["cases"]:
        if c["id"] in W4_PIPELINE_DUAL_IDS:
            source_entries.append((
                "w4-dual-db",
                c,
                "portable/cases/w4_dual_db_setup_base.mac@both",
                ["{{RUN_PREFIX}}-W4-DB1", "{{RUN_PREFIX}}-W4-DB2"],
            ))
        elif c["id"] in w1_t4_7998_ids:
            source_entries.append(("w1-t4-t5", c, "pipeline/setup_t4_7998.mac", "{{RUN_PREFIX}}-T4-X"))
        elif c["id"] in w1_t4_8000_ids:
            source_entries.append(("w1-t4-t5", c, "pipeline/setup_t4_8000.mac", "{{RUN_PREFIX}}-T4"))
    for c in t5_p4["cases"]:
        if c["id"] in w1_p4_ids:
            source_entries.append(("w1-t4-t5", c, "ida_gaps/setup_p4.mac", "{{RUN_PREFIX}}-T5-P4"))
    for c in t5_p5["cases"]:
        if c["id"] in w1_p5_ids:
            source_entries.append(("w1-t4-t5", c, "ida_gaps/setup_p5.mac", "{{RUN_PREFIX}}-T5-P5"))
    for c in t5_p6["cases"]:
        if c["id"] == "S6-flrcov-reorder":
            source_entries.append(("w1-t4-t5", c, "portable/cases/ida_gaps_setup_w1_p6.mac", "{{RUN_PREFIX}}-T5-P6-BB1"))
        elif c["id"] in w1_p6_ids:
            source_entries.append(("w1-t4-t5", c, "portable/cases/ida_gaps_setup_w1_p6.mac", "{{RUN_PREFIX}}-T5-P6"))
        elif c["id"] in W3_T5_P6_STWALL_IDS:
            source_entries.append((
                "w3-t5-stru",
                c,
                [
                    "portable/cases/ida_gaps_setup_w1_p6.mac",
                    "portable/cases/ida_gaps_setup_w3_p6_stwall.mac",
                ],
                "{{RUN_PREFIX}}-T5-P6",
            ))
        elif c["id"] in W3_T5_P6_COFI_IDS:
            source_entries.append((
                "w3-t5-cmpf",
                c,
                [
                    "portable/cases/ida_gaps_setup_w1_p6.mac",
                    "portable/cases/ida_gaps_setup_w3_p6_cofi.mac",
                ],
                "{{RUN_PREFIX}}-T5-P6",
            ))
    t7_stress_routes: dict[str, tuple[str, str]] = {
        "S1-stress-bulk-create-delete": ("stress/setup_bulk.mac", "{{RUN_PREFIX}}-T7-BULK"),
        "S2-stress-bulk-copy-delete": ("stress/setup_bulk.mac", "{{RUN_PREFIX}}-T7-BULK"),
        "D10-stress-rigid-zone-move": ("stress/setup_rigid_attr.mac", "{{RUN_PREFIX}}-T7-RIGID"),
        "A1-stress-bulk-attr-storm": ("stress/setup_rigid_attr.mac", "{{RUN_PREFIX}}-T7-RIGID"),
        "A4-stress-bulk-csg-regen": ("stress/setup_csg.mac", "{{RUN_PREFIX}}-T7-CSG"),
        "D8-stress-room-bulk-members": ("stress/setup_room.mac", "{{RUN_PREFIX}}-T7-RM"),
        "W10-stress-mixed-churn": ("stress/setup_mix_burst.mac", "{{RUN_PREFIX}}-T7-MIX"),
        "W2-stress-rapid-save-chain": ("stress/setup_mix_burst.mac", "{{RUN_PREFIX}}-T7-MIX"),
    }
    for c in t7_stress["cases"]:
        cid_t7 = c["id"]
        if cid_t7 not in t7_stress_routes:
            raise KeyError(f"Unmapped T7 stress case id: {cid_t7}")
        setup_t7, root_t7 = t7_stress_routes[cid_t7]
        source_entries.append(("w5-stress", c, setup_t7, root_t7))
    for c in t5_p1["cases"]:
        if c["id"] in w1_p1_ids:
            source_entries.append(("w1-t5-core", c, "portable/cases/ida_gaps_setup_w1_p1.mac", "{{RUN_PREFIX}}-T5-IDA"))
        elif c["id"] == "S6-bran-reorder":
            source_entries.append((
                "w2-pipe-core",
                c,
                [
                    "portable/cases/ida_gaps_setup_w1_p1.mac",
                    "portable/cases/ida_gaps_setup_w2_p1.mac",
                ],
                "{{RUN_PREFIX}}-T5-IDA",
            ))
        elif c["id"] in W3_T5_STRU_IDS:
            t5_setup = [
                "portable/cases/ida_gaps_setup_w1_p1.mac",
                "portable/cases/ida_gaps_setup_w3_p1.mac",
            ]
            if c["id"] in W3_T5_JOINT_CUT_IDS:
                t5_setup.append("portable/cases/ida_gaps_setup_w3_p1_cut.mac")
            source_entries.append((
                "w3-t5-stru",
                c,
                t5_setup,
                "{{RUN_PREFIX}}-T5-IDA",
            ))
    for c in t5_p2["cases"]:
        if c["id"] in w1_p2_ids:
            source_entries.append(("w1-t5-core", c, "portable/cases/ida_gaps_setup_w1_p2.mac", "{{RUN_PREFIX}}-T5-P2"))
        elif c["id"] in W3_T5_CMPF_IDS:
            source_entries.append((
                "w3-t5-cmpf",
                c,
                [
                    "portable/cases/ida_gaps_setup_w1_p2.mac",
                    "portable/cases/ida_gaps_setup_w3_p2.mac",
                ],
                "{{RUN_PREFIX}}-T5-P2",
            ))
    for c in t5_p3["cases"]:
        if c["id"] in w1_p3_ids:
            source_entries.append(("w1-t5-core", c, "portable/cases/ida_gaps_setup_w1_p3.mac", "{{RUN_PREFIX}}-T5-P3"))
        elif c["id"] == "A8-qualified-spre-clear":
            source_entries.append((
                "w2-pipe-core",
                c,
                [
                    "portable/cases/ida_gaps_setup_w1_p3.mac",
                    "portable/cases/ida_gaps_setup_w2_p3.mac",
                ],
                "{{RUN_PREFIX}}-T5-P3",
            ))

    for batch, c, legacy_setup, export_root in source_entries:
        cid = c["id"]

        setup_rel: str | list[str] | None = None
        if isinstance(legacy_setup, list):
            resolved_setups: list[str] = []
            for item in legacy_setup:
                if item.split("@", 1)[0] in generated_files:
                    resolved_setups.append(item)
                else:
                    raise FileNotFoundError(f"{cid}: missing pre-generated setup {item}")
            setup_rel = resolved_setups
        elif legacy_setup:
            if legacy_setup.split("@", 1)[0] in generated_files:
                setup_rel = legacy_setup
            else:
                setup_src = SUITE_DIR / legacy_setup
                if not setup_src.is_file():
                    raise FileNotFoundError(f"{cid}: missing legacy setup {setup_src}")
                setup_rel = f"portable/cases/{_slug(legacy_setup)}.mac"
                if setup_rel not in generated_files:
                    generated_files[setup_rel] = transform_macro_text(
                        legacy_setup, setup_src.read_text(encoding="utf-8"), is_setup=True
                    )

        chain = c.get("chain")
        if isinstance(chain, str):
            legacy_legs = list(chains_by_id[chain])
        elif isinstance(chain, list):
            legacy_legs = [str(x) for x in chain]
        else:
            legacy_legs = [c["apply"]]
            if c.get("restore"):
                legacy_legs.append(c["restore"])

        multi_save_source_legs = MULTI_SAVE_LEGS_BY_ID.get(cid, frozenset())
        rewrite_uda_text = batch == "w1-t3-uda"
        portable_legs: list[str] = []
        multi_save_portable_legs: list[str] = []
        for leg in legacy_legs:
            leg_path = leg.split("@", 1)[0]
            src_path = SUITE_DIR / leg_path
            if not src_path.is_file():
                raise FileNotFoundError(f"{cid}: missing legacy macro {src_path}")
            is_multi_save_leg = leg_path in multi_save_source_legs
            out_rel = f"portable/cases/{_slug(leg_path)}.mac"
            if out_rel not in generated_files:
                generated_files[out_rel] = transform_macro_text(
                    leg_path,
                    src_path.read_text(encoding="utf-8"),
                    allow_multi_save=is_multi_save_leg,
                    rewrite_uda_text=rewrite_uda_text,
                )
            tag = W4_DUAL_DB_TAG_BY_LEG.get(leg_path, "")
            portable_legs.append(f"{out_rel}{tag}")
            if is_multi_save_leg:
                multi_save_portable_legs.append(out_rel)

        apply_leg = c["apply"] if c.get("apply") else legacy_legs[0]
        apply_leg_path = apply_leg.split("@", 1)[0]
        apply_rel = f"portable/cases/{_slug(apply_leg_path)}.mac{W4_DUAL_DB_TAG_BY_LEG.get(apply_leg_path, '')}"
        if c.get("restore"):
            restore_leg_path = c["restore"].split("@", 1)[0]
            restore_rel = f"portable/cases/{_slug(restore_leg_path)}.mac{W4_DUAL_DB_TAG_BY_LEG.get(restore_leg_path, '')}"
        elif isinstance(chain, list) and len(portable_legs) > 1:
            restore_rel = portable_legs[-1]
        else:
            restore_rel = None
        tier = "A" if cid in TIER_A_IDS else ("B" if cid in TIER_B_IDS else "C")
        if cid in ROOM_ORACLE_IDS:
            oracle = "rvm_attr_room"
        elif cid in ATTR_ONLY_ORACLE_IDS:
            oracle = "attr_only"
        else:
            oracle = "rvm_and_attr"

        # Extract touched portable element names for targeted attr/RVM verification.
        touched: set[str] = set()
        for rel in portable_legs:
            rel_file = rel.split("@", 1)[0]
            for m in re.findall(r"(?:/Copy-of-\{\{RUN_PREFIX_STEM\}\}|\{\{RUN_PREFIX(?:_LOWER)?\}\})-[A-Za-z0-9_-]+", generated_files[rel_file]):
                touched.add(m)

        if batch == "w1-t3-uda":
            case_requires = ["uda_text"]
        elif batch in ("w2-pipe-core", "w2-t3-pipe"):
            case_requires = ["pipe_spec", "pipe_elbo_swap"] if cid in ("E04-spre-swap", "S4-unit-recreate-changed") else ["pipe_spec", "pipe_elbo"]
        elif batch == "w2-t3-uda":
            case_requires = ["pipe_spec", "pipe_elbo", "uda_bend_text"] if cid == "A10-uda-member" else ["pipe_spec", "pipe_elbo", "uda_zone_text_2"]
        elif batch == "w2-pipeconn":
            case_requires = ["pipe_spec", "pipe_nozz_conn"]
        elif batch == "w3-cable":
            case_requires = ["cable_spec"]
        elif batch == "w3-support":
            case_requires = ["pipe_spec", "pipe_hstu_swap", "pipe_tee", "supp_spec", "stru_spec"]
        elif batch == "w3-pjoi":
            if cid == "D5-pjoi-spre":
                case_requires = ["stru_spec", "stru_pjoi", "stru_pjoi_swap"]
            elif cid in W3_PJOI_CUT_IDS:
                case_requires = ["stru_spec", "stru_pjoi", "stru_pjoi_cut"]
            elif cid in W3_PJOI_FREE_IDS:
                case_requires = ["stru_spec", "stru_pjoi", "stru_pjoi_free"]
            else:
                case_requires = ["stru_spec", "stru_pjoi"]
        elif batch == "w3-t5-stru":
            if cid in W3_T5_JOINT_CUT_IDS:
                case_requires = ["stru_spec", "stru_joint_cut"]
            elif cid in W3_T5_P6_STWALL_IDS:
                case_requires = ["stru_spec"]
            else:
                case_requires = ["stru_spec", "stru_joint", "stru_fixing"]
        elif batch == "w3-joint2":
            if cid == "D5-sjoi-spre":
                case_requires = ["stru_spec", "stru_joint", "stru_joint_swap"]
            elif cid in ("D5-sjoi-beam", "D7-sjoi-host", "D7-snod-zdis"):
                case_requires = ["stru_spec", "stru_joint"]
            elif cid == "D5-fixing-spre":
                case_requires = ["stru_spec", "stru_fixing", "stru_fixing_swap"]
            elif cid in ("D5-fixing-beam", "D7-gensec-host", "D7-jldatu-zdis"):
                case_requires = ["stru_spec", "stru_fixing"]
            elif cid == "D5-fixing-endatu":
                case_requires = ["stru_spec", "stru_fixing_end"]
            elif cid == "D5-fixing-endatu-spre":
                case_requires = ["stru_spec", "stru_fixing_end", "stru_fixing_end_swap"]
            elif cid == "D5-pjoi-desp":
                case_requires = ["stru_spec", "stru_pjoi"]
            elif cid == "D5-pjoi-spre-cut":
                case_requires = ["stru_spec", "stru_pjoi", "stru_pjoi_swap"]
            elif cid == "D5-loosejoint-become":
                case_requires = ["stru_spec", "stru_pjoi", "stru_pjoi_swap", "stru_pjoi_loose"]
            else:
                case_requires = ["stru_spec", "stru_pjoi_loose"]
        elif batch == "w3-t5-cmpf":
            case_requires = ["stru_sbfi"]
        elif batch == "w4-dual-db":
            if cid in W4_SUPPORT_DUAL_IDS:
                case_requires = ["dual_db", "pipe_spec", "pipe_hstu_swap", "pipe_tee", "supp_spec"]
            else:
                case_requires = ["dual_db"]
        else:
            case_requires = []

        entry_obj: dict[str, Any] = {
            "id": cid,
            "legacy_id": cid,
            "batch": batch,
            "tier": tier,
            "auto_restore_eligible": tier == "A",
            "expected_net": c["expected_net"],
            "oracle": oracle,
            "requires": case_requires,
            "apply": apply_rel,
            "restore": restore_rel,
            "legs": portable_legs,
            "target_elements": sorted(touched),
        }
        if setup_rel is not None:
            entry_obj["setup"] = setup_rel
        if export_root is not None:
            entry_obj["export_root"] = export_root
        if cid in ALLOW_NOOP_SAVEWORK_IDS:
            entry_obj["allow_noop_savework"] = True
        if multi_save_portable_legs:
            entry_obj["multi_save_legs"] = multi_save_portable_legs
        portable_cases.append(entry_obj)

    # PR-8 catalogue-dependent prototype case (gated cleanly by requires=["pipe_spec"])
    portable_cases.append({
        "id": "P8-pipe-bran-minimal",
        "legacy_id": None,
        "batch": "4a-proto",
        "tier": "C",
        "auto_restore_eligible": False,
        "expected_net": "added",
        "oracle": "rvm_and_attr",
        "requires": ["pipe_spec"],
        "apply": "portable/setup_pipe_portable.mac",
        "restore": "portable/teardown_pipe_portable.mac",
        "legs": [
            "portable/setup_pipe_portable.mac",
            "portable/teardown_pipe_portable.mac",
        ],
        "target_elements": [
            "{{RUN_PREFIX}}-PIPE-PT",
            "{{RUN_PREFIX}}-BRAN-PT",
        ],
    })

    # PR-9 UDA-dependent prototype case (gated cleanly by requires=["uda_text"])
    portable_cases.append({
        "id": "P8-uda-equi-write",
        "legacy_id": None,
        "batch": "4a-proto",
        "tier": "C",
        "auto_restore_eligible": False,
        "expected_net": "modified",
        "oracle": "attr_only",
        "requires": ["uda_text"],
        "apply": "portable/uda_equi_write_apply.mac",
        "restore": "portable/uda_equi_write_restore.mac",
        "legs": [
            "portable/uda_equi_write_apply.mac",
            "portable/uda_equi_write_restore.mac",
        ],
        "target_elements": [
            "{{RUN_PREFIX}}-EQ-A",
        ],
    })

    manifest = {
        "version": 1,
        "generator": "scripts/e3d/increment_suite/tools/migrate_portable_batch2.py",
        "probes": {
            "world": "portable/probe_world.mac",
            "residue": "portable/probe_residue.mac",
            "catalogue": "portable/probe_catalogue.mac",
            "uda": "portable/probe_uda.mac",
            "stru": "portable/probe_stru.mac",
            "supp": "portable/probe_supp.mac",
            "cable": "portable/probe_cable.mac",
            "local_attrs": "portable/probe_local_attrs.mac",
        },
        "summary": {
            "total_cases": len(portable_cases),
            "batch_2a": sum(1 for x in portable_cases if x["batch"] == "2a"),
            "batch_2b": sum(1 for x in portable_cases if x["batch"] == "2b"),
            "batch_3a_nk": sum(1 for x in portable_cases if x["batch"] == "3a-nk"),
            "batch_w1_t3_core": sum(1 for x in portable_cases if x["batch"] == "w1-t3-core"),
            "batch_w1_t3_uda": sum(1 for x in portable_cases if x["batch"] == "w1-t3-uda"),
            "batch_w1_t4_t5": sum(1 for x in portable_cases if x["batch"] == "w1-t4-t5"),
            "batch_w1_t5_core": sum(1 for x in portable_cases if x["batch"] == "w1-t5-core"),
            "batch_w2_pipe_core": sum(1 for x in portable_cases if x["batch"] == "w2-pipe-core"),
            "batch_w2_t3_pipe": sum(1 for x in portable_cases if x["batch"] == "w2-t3-pipe"),
            "batch_w2_t3_uda": sum(1 for x in portable_cases if x["batch"] == "w2-t3-uda"),
            "batch_w2_pipeconn": sum(1 for x in portable_cases if x["batch"] == "w2-pipeconn"),
            "batch_w3_cable": sum(1 for x in portable_cases if x["batch"] == "w3-cable"),
            "batch_w3_support": sum(1 for x in portable_cases if x["batch"] == "w3-support"),
            "batch_w3_pjoi": sum(1 for x in portable_cases if x["batch"] == "w3-pjoi"),
            "batch_w3_t5_stru": sum(1 for x in portable_cases if x["batch"] == "w3-t5-stru"),
            "batch_w3_t5_cmpf": sum(1 for x in portable_cases if x["batch"] == "w3-t5-cmpf"),
            "batch_w3_joint2": sum(1 for x in portable_cases if x["batch"] == "w3-joint2"),
            "batch_w4_dual_db": sum(1 for x in portable_cases if x["batch"] == "w4-dual-db"),
            "batch_w5_stress": sum(1 for x in portable_cases if x["batch"] == "w5-stress"),
            "batch_4a_proto": sum(1 for x in portable_cases if x["batch"] == "4a-proto"),
            "tier_a": sum(1 for x in portable_cases if x["tier"] == "A"),
            "tier_b": sum(1 for x in portable_cases if x["tier"] == "B"),
            "tier_c": sum(1 for x in portable_cases if x["tier"] == "C"),
        },
        "cases": portable_cases,
    }
    return generated_files, manifest


def main() -> int:
    ap = argparse.ArgumentParser(description="Generate or check portable Batch 2 cases and manifest")
    ap.add_argument("--check", action="store_true", help="Verify on-disk files match generator output without writing")
    args = ap.parse_args()

    generated_files, manifest = build_migration()
    manifest_text = json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"

    if args.check:
        mismatches: list[str] = []
        for rel, expected in sorted(generated_files.items()):
            p = SUITE_DIR / rel
            if not p.is_file():
                mismatches.append(f"missing: {rel}")
            elif p.read_text(encoding="utf-8").replace("\r\n", "\n") != expected:
                mismatches.append(f"diff: {rel}")
        # Check for stray generated files in portable/cases/
        if CASES_DIR.is_dir():
            expected_names = {pathlib.Path(rel).name for rel in generated_files}
            for f in sorted(CASES_DIR.glob("*.mac")):
                if f.name not in expected_names:
                    mismatches.append(f"unexpected: portable/cases/{f.name}")
        if not MANIFEST_OUT.is_file() or MANIFEST_OUT.read_text(encoding="utf-8").replace("\r\n", "\n") != manifest_text:
            mismatches.append("diff: portable/portable-manifest.json")
        if mismatches:
            sys.stderr.write("Portable migration out of sync:\n  " + "\n  ".join(mismatches) + "\n")
            return 1
        sys.stdout.write(json.dumps({"status": "ok", "files_checked": len(generated_files) + 1, "summary": manifest["summary"]}) + "\n")
        return 0

    CASES_DIR.mkdir(parents=True, exist_ok=True)
    expected_names = {pathlib.Path(rel).name for rel in generated_files}
    for f in CASES_DIR.glob("*.mac"):
        if f.name not in expected_names:
            f.unlink()
    for rel, content in sorted(generated_files.items()):
        p = SUITE_DIR / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content, encoding="utf-8", newline="\n")
    MANIFEST_OUT.write_text(manifest_text, encoding="utf-8", newline="\n")
    sys.stdout.write(json.dumps({"status": "written", "macros_written": len(generated_files), "summary": manifest["summary"]}) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
