from typing import Any

def baseline(
    dbnum: int, project: str | None = None, with_model: bool = False
) -> dict[str, Any]:
    """给一个从未解析过的 dbnum 补一次全量基线（幂等收口水位与可选模型生成半边）。

    with_model=False（默认）走 ModelHalf::Skip，只落属性面；with_model=True 走
    ModelHalf::Generate，在同一初始化里双 lane 并行直写整库模型并同笔盖 model_sesno。
    返回 {dbnum, planned_roots, elements, with_model, confirmed_empty, model_stamped,
    units_total, units_succeeded, units_failed, units, model, warnings, attribute_writer,
    model_writer}；其中 planned_roots 为向后兼容保留键名，值恒等于 elements（该 dbnum 的
    pe 行数含 WORL，并非模型生成根数）；model 为 TaskModelOutcome 摘要字典或 None
    （含 all_roots_ok、dead_roots、catalogue_sessions、room_generation、units_total、
    units_succeeded、units_failed）。model.catalogue_sessions 是库级目录落款
    {目录库 dbnum: 会话号}，键为字符串形式的 dbnum（如 {"7000": 12}，JSON 化所致）；只在
    all_roots_ok 为真时给出（可能为空字典），all_roots_ok 为假时为 None。"""
