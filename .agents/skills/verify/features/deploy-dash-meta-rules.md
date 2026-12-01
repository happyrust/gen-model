# deploy-dash Meta Rules Management

## Sub-features

- Site switcher (`FleetSidebar` and `#target-site-select`) scoping requests to `/v1/sites/<site>/meta-rules/*`.
- Rule set bar (create, clone, rename, delete, switch active binding).
- Object class and attribute mapping CRUD table (`ide_pre_sym` policy selector, search filter).
- Nominal diameter table CRUD (`prefer_reverse` flag).
- Electrical bulk material table CRUD (`#mr-tab-dq`, `#btn-mr-add-dq`, `#btn-mr-import-dq`, search + pagination across `itemId`, `catrName`, `code`, `name`, `desc`, `standerNum`, `level`).
- Two-step Excel (`布置密码本-新元数据标准映射.xlsx`), DN (`公称直径对照表.txt`), and electrical bulk material (`电气专业大宗材料属性对应关系表.xls` / `.xlsx`) preview + apply modal.
- Cross-site rule bundle copy modal and revision history rollback drawer.

## How to get to it (user POV)

Open `deploy-dash` (`GET /`), enter the agent token if prompted, select the target host and site in the top bar or sidebar, and switch to the Meta Rules tab.

## Driving it with web-walk.js

1. Start an isolated mock agent via `verify-meta-rules.ps1 -Action launch -Mode mock -RunId walk -AgentPort 18697`.
2. Verify API readiness with `verify-meta-rules.ps1 -Action webcheck -Mode mock -RunId walk -AgentPort 18697`.
3. Launch headless Chrome with `--remote-debugging-port=19222` and run `node tools/deploy-dash/tests/web-walk.js 19222 tools/deploy-dash/tests/walk-meta-rules.json --agent-port 18697 --mock-root <work>\mock --pick1 <sample-dn.txt> --shots <evidence-dir>`.
4. Key verified selectors: `#tab-meta-rules`, `#view-meta-rules`, `#mr-set-select`, `#mr-binding-badge`, `#btn-mr-new-set`, `#btn-mr-add-class`, `#mr-tab-dn`, `#btn-mr-add-dn`, `#btn-mr-import-dn`, `#mr-tab-dq`, `#btn-mr-add-dq`, `#btn-mr-import-dq`, `#mr-dq-search`, `#mr-dq-form`, `#mr-dq-tbody`, `#mr-import-modal`, `#btn-mr-revisions`, `#mr-revisions-drawer`, `#btn-mr-copy-site`, `#mr-copy-site-modal`.
5. Tear down spawned Chrome and agent PIDs cleanly with `verify-meta-rules.ps1 -Action teardown`.

## Gotchas

- `deploy-agent` requires a Bearer token on all write endpoints and `/v1/meta-rules/*` endpoints even when `--no-auth` is passed.
- Switching sites must clear cached rule tables via `targetHooks` and cancel in-flight requests with `epoch`.
- Deleting the currently bound rule set is rejected with HTTP 409 `rule_set_in_use`.
