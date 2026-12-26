# -*- coding: utf-8 -*-
"""Draws the figure in docs/core/spec.md: how the current psynive-core is built.

usage: python3 docs/core/architecture.py docs/core/architecture.svg
Green is a part that never calls a model. Purple is an extension that calls a model the host
passes in. Blue is the host's part. The asserts fail when text runs past its box.
"""
import html
import sys

W = 800
FONT = "'Hiragino Sans','Hiragino Kaku Gothic ProN','Noto Sans JP','Yu Gothic',sans-serif"
INK, MUTED = "#1f2328", "#59636e"
GREEN = ("#d9efe1", "#2f855a")
BLUE = ("#dbe9fb", "#2b6cb0")
PURPLE = ("#eae1f8", "#6b46c1")
PAL = {
    "core": GREEN,
    "host": BLUE,
    "ext": PURPLE,
    "box": ("#f5f6f7", "#8a9099"),
    "cell": ("#ffffff", "#c3c9d1"),
}
L, R = 30, 770          # outer left and right
IL, IR = 46, 754        # inner left and right
out = []


def tw(s, fs):
    return sum(fs if ord(c) > 0x2E7F else fs * 0.58 for c in s)


def rect(x, y, w, h, kind, rx=8, sw=1.4):
    fill, stroke = PAL[kind]
    out.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h:.1f}" rx="{rx}" '
               f'fill="{fill}" stroke="{stroke}" stroke-width="{sw}"/>')


def text(x, y, s, fs=13, anchor="start", weight="normal", fill=INK):
    out.append(f'<text x="{x:.1f}" y="{y:.1f}" font-size="{fs}" text-anchor="{anchor}" '
               f'font-weight="{weight}" fill="{fill}">{html.escape(s)}</text>')


def labelled(x, y, w, h, s, kind, fs=12.5, weight="normal"):
    rect(x, y, w, h, kind)
    text(x + w / 2, y + h / 2 + fs * 0.36, s, fs, "middle", weight)


def chip(x, y, s, kind, fs=12.5, h=26, pad=10):
    w = tw(s, fs) + 2 * pad
    labelled(x, y, w, h, s, kind, fs)
    return w


def chips(x, y, items, gap=8, **kw):
    for s, kind in items:
        x += chip(x, y, s, kind, **kw) + gap
    return x - gap


def arrow(x1, y1, x2, y2, both=False, dash=False):
    extra = ' marker-start="url(#tail)"' if both else ""
    extra += ' stroke-dasharray="5 4"' if dash else ""
    out.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{MUTED}" '
               f'stroke-width="1.6" marker-end="url(#head)"{extra}/>')


def llm_badge(x, y):
    """Marks a part that calls an LLM. (x, y) is the top-left corner; 34 x 16."""
    out.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="34" height="16" rx="8" fill="{INK}"/>')
    text(x + 17, y + 11.6, "LLM", 10, "middle", "bold", "#ffffff")


def llm_corner(right, top):
    """Puts the badge on the top-right corner of a box."""
    llm_badge(right - 40, top - 11)


def write(path, height):
    head = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {height}" width="{W}" height="{height}" '
            f'font-family="{FONT}">\n'
            '<defs>'
            f'<marker id="head" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto">'
            f'<path d="M0,0 L10,5 L0,10 z" fill="{MUTED}"/></marker>'
            f'<marker id="tail" viewBox="0 0 10 10" refX="1" refY="5" markerWidth="7" markerHeight="7" orient="auto">'
            f'<path d="M10,0 L0,5 L10,10 z" fill="{MUTED}"/></marker>'
            '</defs>\n'
            f'<rect x="0" y="0" width="{W}" height="{height}" fill="#ffffff"/>\n')
    open(path, "w", encoding="utf-8").write(head + "\n".join(out) + "\n</svg>\n")
    print("ok", W, height, len(out), "要素")


def entry(x, y, w, h, name, note, kind, fs=12):
    assert tw(name, fs) <= w - 16 and tw(note, 10.5) <= w - 16, (name, note)
    rect(x, y, w, h, kind)
    text(x + w / 2, y + h / 2, name, fs, "middle")
    text(x + w / 2, y + h / 2 + 14, note, 10.5, "middle", fill=MUTED)


def ext_corner(right, top, label):
    """Marks the optional extension of a model-free entry on its top-right corner."""
    w = tw(label, 10) + 14
    out.append(f'<rect x="{right - w - 6:.1f}" y="{top - 8:.1f}" width="{w:.1f}" height="16" rx="8" '
               f'fill="{PURPLE[0]}" stroke="{PURPLE[1]}" stroke-width="1.2"/>')
    text(right - w / 2 - 6, top + 3.8, label, 10, "middle")


def muted(x, y, s, fs=12):
    assert x + tw(s, fs) <= IR, s
    text(x, y, s, fs, fill=MUTED)


# ---- title and legend
text(L, 40, "psynive-core の構成（いまのコード）", 21, weight="bold")
text(L, 64, "入口、状態を変える道、2 つの DB と、モデルを呼ぶ場所。", 13, fill=MUTED)
end = chips(L, 78, [("モデルを呼ばない（基本の機能）", "core"), ("モデルを呼ぶ拡張（使う側が選ぶ）", "ext"),
                    ("使う側（ホスト）が担う", "host")])
assert end <= R, end
llm_badge(L, 116)
text(L + 42, 128.5, "文を作る LLM を呼ぶ部分。埋め込みのモデルには付けない。", 12.5)

# ---- the host
top = 152
rect(L, top, R - L, 228, "box")
text(IL, top + 24, "ホスト（使う側のアプリと AI）", 14, weight="bold")
muted(IL, top + 44, "相手と話し、応答を作るのはホスト。SDK は応答を作らず、材料と規則を受け持つ。", 12.5)
x = IL
for s, kind, llm in [("応答を作る", "host", True), ("提案を組む（任意）", "host", False),
                     ("材料から答えを作る（任意）", "host", True)]:
    w = chip(x, top + 58, s, kind)
    if llm:
        llm_corner(x + w, top + 58)
    x += w + 8
assert x - 8 <= IR, x
muted(IL, top + 106, "単体では Home・Persona・Psynive を使い、ホストの DB を借りるときは SharedPersona を使う。")
muted(IL, top + 124, "psynive-ops learn は Persona::learner で models.json を読み、指定の処理を進める。")
muted(IL, top + 142, "psynive-ops admin で、人が会話の原文を残して学びを取り消す。")
x = IL
for s, llm in [("ReflectionGenerator（内省・まとめ）", True), ("Generator（知識グラフ）", True),
               ("Embedding（埋め込み）", False)]:
    w = chip(x, top + 166, s, "ext", fs=12)
    if llm:
        llm_corner(x + w, top + 166)
    x += w + 8
assert x - 8 <= IR, x
muted(IL, top + 212, "Embedding は、呼び手、材料の許可、1 回の件数、類似度の下限をまとめて渡す。")
host_bottom = top + 228

# ---- the SDK
sdk_top = host_bottom + 44
arrow(250, host_bottom + 2, 250, sdk_top - 3)
text(260, host_bottom + 26, "入口を呼ぶ", 11.5, fill=MUTED)
arrow(550, sdk_top - 2, 550, host_bottom + 3, dash=True)
text(560, host_bottom + 26, "拡張では、渡されたモデルを呼ぶ", 11.5, fill=MUTED)
sdk_slot = len(out)
text(IL, sdk_top + 26, "psynive-core（以下は Psynive の主な入口）", 15, weight="bold")
muted(IL, sdk_top + 46, "守るのは、状態を変えてよい条件と、だれの材料をだれに渡すか。材料の解釈は、使う側の AI に委ねる。")
muted(IL, sdk_top + 64, "1 つのフォルダに 1 つの人格。persona.db（人格の状態）と memory.db（原文と知識）を開き、Seed を一度だけ取り込む。")

y = sdk_top + 96
col = (IR - IL - 16) / 2
text(IL, y, "会話の保存と、応答の材料", 13, weight="bold")
text(IL + col + 16, y, "人格の状態と、履歴を読む", 13, weight="bold")
left = [("record_utterance", "相手の発言を保存し、痕跡を 1 つ作る"),
        ("prepare_turn_context", "応答の材料を返す。考え、会話、検索、覚え書き、背景"),
        ("record_turn", "人格の応答を保存する。痕跡は作らない"),
        ("record_note・record_background", "覚え書きと背景を足す。原文の記憶にだけ持つ"),
        ("search_memories", "相手に渡せる原文を、一致の順に、全文で引く"),
        ("find_memories・memory_context", "相手に渡せる原文を、新しい順か、会話の前後から、全文で引く")]
right = [("list_beliefs・list_values", "考えと価値観の、いまの状態"),
         ("list_traces", "相手の痕跡を、発言の順に読む"),
         ("state_version・list_*_events", "版と、操作の記録"),
         ("reflection_status・list_model_calls", "内省の進み具合、リース、内省・まとめの呼出しの記録"),
         ("search_knowledge", "証拠をすべて読める、背景の公開済み Claim を引く"),
         ("find_forget_candidates", "会話と覚え書きから、忘却の候補を探す")]
assert len(left) == len(right)
for i, ((ln, lnote), (rn, rnote)) in enumerate(zip(left, right)):
    ey = y + 12 + i * 52
    if ln == "search_memories":
        text(IL, ey + 18, "記憶と知識を引く・忘却の候補を確かめる", 13, weight="bold")
        y += 40
        ey += 40
    entry(IL, ey, col, 40, ln, lnote, "core")
    entry(IL + col + 16, ey, col, 40, rn, rnote, "core")
    if ln == "prepare_turn_context":
        ext_corner(IL + col, ey, "Embedding で、許した材料を意味でも探す")
    if ln == "search_memories":
        ext_corner(IL + col, ey, "Embedding で、意味でも探す")
    if rn == "search_knowledge":
        ext_corner(IR, ey, "背景を許した Embedding で、意味でも探す")

y += 12 + len(left) * 52 + 22
text(IL, y, "状態を変える（会話の合間）。答えを作るのが SDK でもホストでも、同じ検査を通る", 13, weight="bold")
pw, gx, gw = 330, IL + 330 + 48, 176


def lane(top, title, sources, checks):
    """Stacked sources on the left, one check box on the right. Returns the box's bottom."""
    for i, (name, note, kind, llm) in enumerate(sources):
        ey = top + i * 54
        entry(IL, ey, pw, 44, name, note, kind, 11.5)
        if llm:
            llm_corner(IL + pw, ey)
        arrow(IL + pw + 2, ey + 22, gx - 3, ey + 22)
    h = (len(sources) - 1) * 54 + 44
    rect(gx, top, gw, h, "core")
    text(gx + gw / 2, top + 22, title, 12.5, "middle", "bold")
    pitch = (h - 34) / len(checks)
    for i, c in enumerate(checks):
        assert tw(c, 11) <= gw - 16, c
        text(gx + gw / 2, top + 30 + pitch * (i + 0.7), c, 11, "middle")
    return top + h


py = y + 12
proposal_bottom = lane(py, "提案の検査", [
    ("apply_proposal", "ホストが組んだ提案を、そのまま渡す", "core", False),
    ("run_reflection_step", "内省。SDK が ReflectionGenerator を呼ぶ", "ext", True),
    ("prepare_reflection", "材料を返す。答えは ReflectionMaterial::proposal で読む", "core", False),
], ["版の照合", "同じ提案 ID は前の結果", "痕跡・原文・読んだ発言", "考えと価値観の規則"])
merge_top = proposal_bottom + 16
merge_bottom = lane(merge_top, "まとめの検査", [
    ("run_consolidation_step", "まとめる手順。SDK が ReflectionGenerator を呼ぶ", "ext", True),
    ("prepare_consolidation", "材料を返す。答えは apply_consolidation_reply で戻す", "core", False),
], ["版の照合", "まだ答えていない候補の組", "元と支えの規則"])
ax = gx + gw + 30
rect(ax, py, IR - ax, merge_bottom - py, "core")
reflect_x = ax + (IR - ax) / 2
mid = (py + merge_bottom) / 2
text(reflect_x, mid - 4, "状態に反映", 12.5, "middle")
assert tw("1 つのトランザクション", 10) <= IR - ax - 8
text(reflect_x, mid + 14, "1 つのトランザクション", 10, "middle", fill=MUTED)
arrow(gx + gw + 2, (py + proposal_bottom) / 2, ax - 3, (py + proposal_bottom) / 2)
arrow(gx + gw + 2, (merge_top + merge_bottom) / 2, ax - 3, (merge_top + merge_bottom) / 2)
gh = merge_bottom - py
y = py + gh + 22
muted(IL, y, "内省の提案は apply_proposal へ。Learner は内省とまとめでリースを共有し、生成中は DB を閉じる。", 11)
y += 14
half = (reflect_x - 24 - IL - 16) / 2
entry(IL, y, half, 40, "forget_preview・forget_execute", "下見との照合には forget_execute_checked を使う", "core")
entry(IL + half + 16, y, half, 40, "preview_admin_change・apply_admin_change", "人の手で取り消す。版を照合する", "core")
change_bottom = y + 40

# ---- persona.db
db_top = change_bottom + 34
arrow(reflect_x, merge_bottom + 2, reflect_x, db_top - 3)
rect(IL, db_top, IR - IL, 114, "cell")
text(IL + 16, db_top + 24, "persona.db（人格の状態）", 13, weight="bold")
muted(IL + 16 + tw("persona.db（人格の状態）", 13) + 12, db_top + 24, "出所と忘却の控え。内省・まとめの learning_lease と埋め込みの vector_lease は独立", 11.5)
end = chips(IL + 16, db_top + 38, [("Seed（気質・価値観・声・初めの考え）", "box"), ("考えと証拠の台帳", "box"),
                                   ("痕跡", "box"), ("取って代わる関係", "box"), ("例外の関係", "box")], fs=12)
assert end <= IR - 16, end
end = chips(IL + 16, db_top + 72, [("まとめの元と、見せたもの", "box"), ("提案が読んだ発言", "box"),
                                   ("版と操作の記録", "box"), ("内省の進み具合", "box"), ("内省・まとめの呼出し", "box")], fs=12)
assert end <= IR - 16, end
y = db_top + 144
text(IL, y, "記憶を育てる", 13, weight="bold")
muted(IL + 104, y, "人格の提案やまとめの検査は通らず、memory.db に書く。")
entry(IL, y + 18, col, 44, "run_vector_step", "許した会話、背景と、背景から作った知識を埋め込む", "ext")
entry(IL + col + 16, y + 18, col, 44, "run_knowledge_step", "共通とその相手の背景から、知識グラフを作る", "ext")
llm_corner(IR, y + 18)
sdk_bottom = y + 78
fill, stroke = "#f5f6f7", "#8a9099"
out.insert(sdk_slot, f'<rect x="{L}" y="{sdk_top}" width="{R - L}" height="{sdk_bottom - sdk_top}" rx="8" '
                     f'fill="{fill}" stroke="{stroke}" stroke-width="1.4"/>')

# ---- memnive-core
mem_top = sdk_bottom + 34
arrow(400, sdk_bottom + 2, 400, mem_top - 3)
text(410, sdk_bottom + 22, "内包。原文と、Vector・知識グラフの保存と検索", 11.5, fill=MUTED)
rect(L, mem_top, R - L, 136, "box")
text(IL, mem_top + 25, "memnive-core（memory.db。原文と知識の記憶）", 14, weight="bold")
muted(IL, mem_top + 44, "2 つの DB にまたがるトランザクションはない。発言と応答は、原文を先に保存し、人格側に出所を記す。")
end = chips(IL, mem_top + 56, [("原文の保存と字句検索", "core"), ("相手ごとの覚え書き", "core"),
                               ("背景（共通と相手ごと）", "core")])
assert end <= IR, end
end = chips(IL, mem_top + 98, [("意味検索（Embedding を渡したとき）", "ext"),
                               ("背景の知識グラフを作る（Claim・Topic・Entity）", "ext")])
assert end <= IR, end
llm_corner(end, mem_top + 98)
H = mem_top + 136 + 24

write(sys.argv[1], H)
