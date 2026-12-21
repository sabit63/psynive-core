# -*- coding: utf-8 -*-
"""Draws the figure in docs/mcp/decisions.md: a persona hosted inside memnive.

usage: python3 docs/mcp/architecture.py docs/mcp/architecture.svg
Blue is memnive. Green is psynive-core, the persona SDK. White is a file or a database.
The asserts fail when text runs past its box.
"""
import html
import sys

W = 800
FONT = "'Hiragino Sans','Hiragino Kaku Gothic ProN','Noto Sans JP','Yu Gothic',sans-serif"
INK, MUTED = "#1f2328", "#59636e"
PAL = {
    "sdk": ("#d9efe1", "#2f855a"),
    "memnive": ("#dbe9fb", "#2b6cb0"),
    "box": ("#f5f6f7", "#8a9099"),
    "file": ("#ffffff", "#8a9099"),
}
L, R = 30, 770          # outer left and right
IL, IR = 46, 754        # inner left and right
COL = (IR - IL - 16) / 2
RIGHT = IL + COL + 16   # left edge of the right column
out = []


def tw(s, fs):
    return sum(fs if ord(c) > 0x2E7F else fs * 0.58 for c in s)


def rect(x, y, w, h, kind):
    fill, stroke = PAL[kind]
    out.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h:.1f}" rx="8" '
               f'fill="{fill}" stroke="{stroke}" stroke-width="1.4"/>')


def text(x, y, s, fs=13, anchor="start", weight="normal", fill=INK):
    out.append(f'<text x="{x:.1f}" y="{y:.1f}" font-size="{fs}" text-anchor="{anchor}" '
               f'font-weight="{weight}" fill="{fill}">{html.escape(s)}</text>')


def muted(x, y, s, fs=12, limit=IR):
    assert x + tw(s, fs) <= limit, s
    text(x, y, s, fs, fill=MUTED)


def chips(x, y, items, fs=12.5, h=26, pad=10, gap=8):
    for s, kind in items:
        w = tw(s, fs) + 2 * pad
        rect(x, y, w, h, kind)
        text(x + w / 2, y + h / 2 + fs * 0.36, s, fs, "middle")
        x += w + gap
    assert x - gap <= R, items


def panel(x, y, w, title, lines, kind, fs=11.5):
    """A titled box with one fact per line. Returns its bottom."""
    assert tw(title, 12.5) <= w - 24, title
    h = 42 + 18 * (len(lines) - 1) + 14
    rect(x, y, w, h, kind)
    text(x + 12, y + 22, title, 12.5, weight="bold")
    for i, s in enumerate(lines):
        assert tw(s, fs) <= w - 24, s
        text(x + 12, y + 42 + i * 18, s, fs)
    return y + h


def arrow(x, y1, y2, both=False):
    tail = ' marker-start="url(#tail)"' if both else ""
    out.append(f'<line x1="{x:.1f}" y1="{y1:.1f}" x2="{x:.1f}" y2="{y2:.1f}" stroke="{MUTED}" '
               f'stroke-width="1.6" marker-end="url(#head)"{tail}/>')


def write(path, height):
    head = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {height}" width="{W}" height="{height}" '
            f'font-family="{FONT}">\n'
            '<defs>'
            '<marker id="head" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto">'
            f'<path d="M0,0 L10,5 L0,10 z" fill="{MUTED}"/></marker>'
            '<marker id="tail" viewBox="0 0 10 10" refX="1" refY="5" markerWidth="7" markerHeight="7" orient="auto">'
            f'<path d="M10,0 L0,5 L10,10 z" fill="{MUTED}"/></marker>'
            '</defs>\n'
            f'<rect x="0" y="0" width="{W}" height="{height}" fill="#ffffff"/>\n')
    open(path, "w", encoding="utf-8").write(head + "\n".join(out) + "\n</svg>\n")
    print("ok", W, height, len(out), "要素")


# ---- title and legend
text(L, 40, "memnive に載せた人格の構成", 21, weight="bold")
muted(L, 64, "ホストに登録する MCP サーバーは memnive の 1 つ、Hook も 1 組。人格の SDK は、Worker が呼ぶ。", 13, R)
chips(L, 78, [("memnive", "memnive"), ("psynive-core（人格の SDK）", "sdk"), ("ファイルと DB", "file")])

# ---- the host
top = 124
rect(L, top, R - L, 132, "box")
text(IL, top + 24, "ホスト（Claude Code）", 14, weight="bold")
muted(IL, top + 44, "応答を作るのは、ホストの AI。psynive-mcp は登録しない。道具の名前と引数は、人格のオンとオフで変わらない。")
host_bottom = panel(IL, top + 58, COL, "MCP サーバー: memnive（1 つ）",
                    ["memory_read・memory_write・memory_forget"], "memnive")
panel(RIGHT, top + 58, COL, "Hook: memnive（1 組）", ["ターンの開始と終了、道具のあと"], "memnive")

# ---- the two short-lived memnive processes
row = top + 132 + 40
arrow(IL + COL / 2, host_bottom + 2, row - 3, both=True)
text(IL + COL / 2 + 10, row - 14, "道具の呼出しと応答", 11.5, fill=MUTED)
arrow(RIGHT + COL / 2, host_bottom + 2, row - 3, both=True)
text(RIGHT + COL / 2 + 10, row - 14, "Hook の入力と、足す文脈", 11.5, fill=MUTED)
serve_bottom = panel(IL, row, COL, "memnive serve（MCP）",
                     ["道具の要求を、Worker に渡す", "人格がオンかどうかで、応答が変わる",
                      "DB は開かない"], "memnive")
hook_bottom = panel(RIGHT, row, COL, "memnive __hook（Hook）",
                    ["開始: Worker に人格の文脈を尋ねて、出力に足す", "終了: 発言と応答を、ターンの控えにそろえる",
                     "作業の自動保存と促しは、今のまま"], "memnive")
assert serve_bottom == hook_bottom

# ---- the per-turn record, between the hook and the worker
note_x, note_top = 470, hook_bottom + 18
note_bottom = panel(note_x, note_top, IR - note_x, "ターンごとの控え（1 ターン 1 ファイル）",
                    ["開始で発言を書き、終了で応答をそろえる"], "file")
worker_top = note_bottom + 28
arrow(612, hook_bottom + 2, note_top - 3)
arrow(612, note_bottom + 2, worker_top - 3)
muted(622, note_bottom + 18, "Worker が拾う", 11.5)
arrow(130, serve_bottom + 2, worker_top - 3, both=True)
text(140, worker_top - 30, "IPC: 道具の要求と応答", 11.5, fill=MUTED)
arrow(440, hook_bottom + 2, worker_top - 3, both=True)
assert 432 - tw("IPC: 文脈の問い合わせ", 11.5) >= 140 + tw("IPC: 道具の要求と応答", 11.5) + 8
text(432, worker_top - 30, "IPC: 文脈の問い合わせ", 11.5, "end", fill=MUTED)

# ---- the worker
worker_slot = len(out)
text(IL, worker_top + 24, "memnive の Worker（DB を開けるのは、ここだけ）", 14, weight="bold")
muted(IL, worker_top + 44, "人格がオンのフォルダでは、SDK を呼ぶ分岐が足される。人格を使っていないフォルダの動きは、変わらない。")
work_bottom = panel(IL, worker_top + 58, COL, "作業の記憶（フォルダに結ぶ）",
                    ["読む・書く・忘れる", "会話の自動保存", "知識の生成と埋め込み", "（どれも、許した Scope だけ）"], "memnive")
branch_bottom = panel(RIGHT, worker_top + 58, COL, "人格がオンのとき",
                      ["フォルダの設定から、人格と相手を引く", "memory_read: 人格の覚え書きと背景を、読める範囲に足す",
                       "memory_write: 覚え書きのときだけ、SDK を通す",
                       "memory_forget: 人格の会話と覚え書きは、SDK が消す"], "memnive")
assert work_bottom == branch_bottom
sdk_top = branch_bottom + 30
arrow(RIGHT + COL / 2, branch_bottom + 2, sdk_top - 3)
sdk_bottom = panel(RIGHT, sdk_top, COL, "psynive-core の SharedPersona",
                   ["1 つの操作のあいだだけ開き、終わると捨てる", "文脈の準備、発言と応答の 1 組の保存、覚え書き",
                    "記憶を引く。忘却は、結び付く考えと痕跡まで消す",
                    "学び（内省とまとめ）は、選んだときだけ、裏で動かす"], "sdk")
for i, s in enumerate(["予約の名前（psynive-）の Scope は、", "作業の読み書き、自動保存、生成、",
                       "埋め込みの対象にしない。"]):
    muted(100, sdk_top + 22 + i * 18, s, 11.5, IL + COL)
worker_bottom = sdk_bottom + 18
fill, stroke = PAL["box"]
out.insert(worker_slot, f'<rect x="{L}" y="{worker_top}" width="{R - L}" height="{worker_bottom - worker_top}" '
                        f'rx="8" fill="{fill}" stroke="{stroke}" stroke-width="1.4"/>')

# ---- what is stored under the memnive home
home_top = worker_bottom + 40
home_slot = len(out)
store_top = home_top + 16
inner = 216
db_w = 12 + inner + 12 + inner + 12
db_h = 110
rect(IL, store_top, db_w, db_h, "file")
scope_top = store_top + 12
scope_bottom = panel(IL + 12, scope_top, inner, "作業の Scope",
                     ["フォルダに結ぶ。読み書きは、", "フォルダの設定が決める"], "box", 11)
panel(IL + 24 + inner, scope_top, inner, "人格の Scope（psynive-…）",
      ["人格と相手に結ぶ。会話、覚え書き、", "背景。保存と削除は SDK を通す"], "sdk", 11)
text(IL + 12, scope_bottom + 17, "memnive の DB（memnive-core。原文と知識）", 12.5, weight="bold")
assert scope_bottom + 24 <= store_top + db_h
state_x = IL + db_w + 16
state_bottom = panel(state_x, store_top, IR - state_x, "personas/<人格>/persona.db",
                     ["人格の状態。Seed、考えと証拠、", "痕跡、相手と Scope の対応、", "忘却の控え。原文は持たない", ""],
                     "sdk", 11)
assert state_bottom == store_top + db_h
work_x, scope_x, state_mid = 80, RIGHT + 30, (state_x + IR) / 2
assert scope_x < IL + 24 + 2 * inner
arrow(work_x, work_bottom + 2, scope_top - 3)
arrow(scope_x, sdk_bottom + 2, scope_top - 3)
muted(scope_x + 8, worker_bottom + 24, "原文", 11.5)
arrow(state_mid, sdk_bottom + 2, store_top - 3)
muted(state_mid + 8, worker_bottom + 24, "考えと痕跡", 11.5)
settings_top = store_top + db_h + 12
settings_bottom = panel(IL, settings_top, COL, "directories.v1.json（フォルダの設定）",
                        ["persona の欄: どの人格と、どの相手として話すか", "親の設定が子に効き、止めた場所では人格も止まる"],
                        "file", 11)
panel(RIGHT, settings_top, COL, "人格の Scope の対応（memnive の設定）",
      ["Scope の ID ごとに、人格・相手・用途を持つ", "対応のない予約名の Scope は、読ませない"], "file", 11)
text(IL, settings_bottom + 24, "memnive の家（~/.memnive）", 13, weight="bold")
home_bottom = settings_bottom + 36
out.insert(home_slot, f'<rect x="{L}" y="{home_top}" width="{R - L}" height="{home_bottom - home_top}" '
                      f'rx="8" fill="{fill}" stroke="{stroke}" stroke-width="1.4"/>')
muted(L, home_bottom + 26, "単体の psynive-mcp は、~/.psynive に自分の家を持つ。memnive とは、一緒に登録しない。")

write(sys.argv[1], home_bottom + 46)
