# C3-4 / R23 取证篇：`idlist.active` 什么时候为假 · 静态判词与残余未知项

> 对应矩阵用例：`docs/specs/core3d-partial-update-test-cases.md` §5 **C3-4**（覆盖 R23，
> 性质是取证不是断言）。配套半条：`src/data_interface/core3d_reference.rs` →
> `c3_4_inactive_id_list_marks_every_primitive_absent`（把 core 的这条边界钉成有名有姓的行为）。
>
> **来源说明（重要）**：`core3d-partial-update-conformance.md` §R23（:713-740）引用的
> 原始取证文 `docs/evidence/2026-09-04-ida-core3d-partial-update-recheck.md` **在仓里不存在**
> （全仓无此文件名，`docs/evidence/` 目录无 09-04 条目）。本文把该节保留下来的反汇编证据
> 整理成矩阵要求的那篇「新开一篇」；反汇编行全部转引自 conformance 文档，未重新开 IDA。

## 1. 问题

core `AbsentPrimitives`（`0x1047BE10`）里：

```
idlist = GetIDList()
for p in Members(e, Primitive):
    present = idlist.active and idlist.exists(p)
    if not present: push(p, AbsentPrimitive=5)
idlist.release()
```

`idlist.active`（`PDMS_Idlist2 +0x18`）为假时 `present` 直接取 0——**整棵子树的
primitive 全部入队 state 5**，在 pass 3 被逐个擦掉；而 pass 2 刚刚把这个块画完。
矩阵要求回答的是：这个 `+0x18` 位在 live 进程上**什么时候**会是假。

## 2. 静态证据（转引自 conformance §R23，地址为原取证当日 E3D 3.1 二进制）

```
PDMS_Idlist_base::isValid()          0x1041AE10:  mov al, [ecx+18h]; retn   ← +0x18 就是 isValid
PDMS_Idlist_base::PDMS_Idlist_base() 0x10479192:  mov word ptr [esi+18h], 100h
                                                  ← 默认构造：+0x18 = 0（假）
PartialUpdateDesiMgr::ExistsIDList() 0x1047D364:  cmp byte ptr [ecx+18h], 0 → 假就直接返回 false
```

两个 `PDMS_Idlist2` 构造（`0x104C5930` 带元素 / `0x104C5AC0` 默认）本身都不写
`+0x18`，只清 `+0x1C/+0x20/+0x24` 后转交基类——那一位完全由基类的两个构造决定。

## 3. 判词（与 ★0904 结案口径一致）

`GetIDList`（`0x1047D650`）走 else 分支（VIEW 无有效 `IDLN`）时返回的清单
`isValid` **恒为假**，`AbsentPrimitives` 于是把整棵子树的 primitive 全判缺失。

**这是构造函数写死的，不是概率问题。** 「live 进程上观察取值」这一步由静态分析
取代——两个构造函数里这一位没有任何运行期输入能翻成 1。

## 4. 残余未知项（live 取证**仍**欠着的部分）

判死的是「清单不活跃 ⇒ 全判缺失」这条**机制**；没判死的是**触发条件**：

- 「VIEW 无有效 `IDLN`」在 core 的真实 partial-update 流程里**什么时候发生**，
  反汇编只给了 else 分支的存在性，没给它的触发频率/前置条件。要不要在 live
  上抓取决于移植方案想不想复现这条分支——若按 §5 纪律不照抄，则不需要。

## 5. 移植纪律（conformance §R23 原文口径，本文转录）

照抄这条 = 照抄一个会把刚画好的东西擦掉的分支。
我们这边的对应物应当把「清单不可用」当成**前置条件失败**（不做回收、出声），
而不是当成「全部缺失」。

现行落库侧对照（ADR-088，conformance §R22 ★1027 改挂）：我方用「根回执 +
谓词整片删 + 投影重插」兑现缺席回收，**没有**「清单不可用 → 全部缺失」这一档；
无回执的根走 `WriteMode::Incremental` 不整片删——方向与上一条纪律一致。

## 6. 待办

- [x] `+0x18` 语义：基类 `isValid`，构造函数写死（静态已结案）
- [ ] 「VIEW 无有效 `IDLN`」的触发场景：仅在决定复现 core 该分支时才需要 live 抓；
      现行移植纪律（前置失败、出声）下**不需要**
- [ ] T3.1/R22 移植评审时引用本文 + conformance §R23，确认回收路径无此分支
