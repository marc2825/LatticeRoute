"use strict";

const byId = (id) => document.getElementById(id);
const kinds = { constant_product: "定積", concentrated: "集中流動性", order_book: "指値板" };
const lineStyles = { concentrated: [6, 5], order_book: [2, 5] };
const number = new Intl.NumberFormat("ja-JP");
const tokenName = (token) => `T${token}`;
const amount = (raw) => {
  if (typeof raw === "number" && Number.isSafeInteger(raw) && raw >= 0) return BigInt(raw);
  if (typeof raw !== "string" || !/^(?:0x[0-9a-f]+|\d+)$/i.test(raw)) throw Error("取引量の形式が正しくありません");
  return BigInt(raw);
};

let opened = {};
let view;
let selected = -1;

function decodeMarket(document) {
  if (document?.problem && document.version !== 1) throw Error("プロトコル v1 の問題を選択してください");
  const spec = document?.problem;
  if (spec && !["standard", "costed", "market"].includes(spec.kind)) throw Error("未対応の市場形式です");
  const payload = spec?.kind === "costed" ? spec.data?.problem : spec?.data ?? document;
  const market = payload?.market;
  if (!Number.isSafeInteger(market?.token_count) || market.token_count < 0 || !Array.isArray(market?.pools)) {
    throw Error("市場スナップショットまたは問題を選択してください");
  }
  const pools = market.pools.map((entry, id) => {
    const { kind, data } = entry.kind ? entry : { kind: "constant_product", data: entry };
    if (!Object.hasOwn(kinds, kind) || data?.tokens?.length !== 2 || data.tokens[0] === data.tokens[1]
      || data.tokens.some((token) => !Number.isSafeInteger(token) || token < 0 || token >= market.token_count)) {
      throw Error(`プール ${id} のトークンが不正です`);
    }
    return { id, kind, tokens: data.tokens };
  });
  return { pools, tokenCount: market.token_count, objective: payload.objective, revision: document.revision };
}

function decodeRoutes(submission, pools) {
  if (!submission) return [];
  if (submission.version !== 1) throw Error("プロトコル v1 の取引計画を選択してください");
  if (submission.proposal?.status === "no_candidate") return [];
  const plan = submission.proposal?.plan;
  if (submission.proposal?.status !== "candidate" || !["standard", "costed"].includes(plan?.kind)) {
    throw Error("取引計画の形式が正しくありません");
  }
  const routes = plan.kind === "standard" ? [plan.data] : plan.data?.routes;
  if (!Array.isArray(routes) || routes.some((route) => !Array.isArray(route?.swaps))) throw Error("経路一覧が見つかりません");
  return routes.filter((route) => route.swaps.length > 0).map((route) => route.swaps.map((swap) => {
    const pool = pools[swap.pool];
    if (!Number.isSafeInteger(swap.pool) || !pool?.tokens.includes(swap.token_in)) {
      throw Error("計画のプールかトークンが市場に存在しません");
    }
    return { pool, tokenIn: swap.token_in, out: pool.tokens.find((token) => token !== swap.token_in), input: amount(swap.amount_in) };
  }));
}

function decodeVerdict(judgment) {
  if (!judgment) return { status: "pending" };
  if (judgment.status === "rejected" || judgment.status === "no_candidate") return { status: judgment.status, reason: judgment.reason };
  const checked = judgment.evaluation?.data;
  if (judgment.status !== "verified" || !checked || !judgment.score || typeof judgment.score.negative !== "boolean") {
    throw Error("独立評価器が出力した採点結果を選択してください");
  }
  const gross = checked.gross ?? checked;
  return {
    status: "verified",
    score: amount(judgment.score.magnitude) * (judgment.score.negative ? -1n : 1n),
    cost: checked.charges ? amount(checked.charges.total) : 0n,
    pools: gross.pools_used,
    routes: checked.routes_used,
    spent: gross.spent_input == null ? null : amount(gross.spent_input),
  };
}

function show(dataset) {
  const market = decodeMarket(dataset.instance);
  const routes = decodeRoutes(dataset.submission, market.pools);
  const verdict = decodeVerdict(dataset.judgment);
  opened = dataset;
  selected = -1;
  view = { market, routes, verdict };
  byId("error").hidden = true;
  byId("dataset").textContent = [dataset.name, market.revision].filter(Boolean).join(" · ");
  const statuses = { verified: "検証済み", rejected: "棄却", no_candidate: "候補なし", pending: "未採点" };
  byId("verdict").textContent = statuses[verdict.status];
  byId("verdict").dataset.state = verdict.status;
  byId("verdict-detail").textContent = verdict.reason ?? (verdict.status === "verified" ? "読み込んだ独立採点" : "");
  const isArbitrage = market.objective?.kind === "arbitrage";
  byId("score-label").textContent = isArbitrage ? "純利益" : "純出力";
  byId("score").textContent = verdict.score === undefined ? "—" : number.format(verdict.score);
  byId("cost").textContent = verdict.cost === undefined ? "—" : number.format(verdict.cost);
  const settle = isArbitrage ? market.objective.token : market.objective?.token_out;
  for (const id of ["score-unit", "cost-unit"]) byId(id).textContent = settle === undefined ? "最小単位" : `${tokenName(settle)} の最小単位`;
  const used = new Set(routes.flat().map((hop) => hop.pool.id)).size;
  byId("counts").textContent = `${verdict.routes ?? routes.length} / ${verdict.pools ?? used}`;
  const source = market.objective?.token_in;
  byId("turnover").textContent = verdict.spent == null ? "" : `投入 ${number.format(verdict.spent)}${source === undefined ? "" : ` ${tokenName(source)}`}`;
  renderFilters();
  renderSteps();
  draw();
}

function renderFilters() {
  const filters = byId("filters");
  filters.replaceChildren();
  if (view.routes.length < 2) return;
  for (let index = -1; index < view.routes.length; index++) {
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = index < 0 ? "すべて" : `経路 ${index + 1}`;
    button.setAttribute("aria-pressed", String(index === selected));
    button.addEventListener("click", () => {
      selected = index;
      for (const child of filters.children) child.setAttribute("aria-pressed", String(child === button));
      renderSteps();
      draw();
    });
    filters.append(button);
  }
}

function renderSteps() {
  const steps = byId("steps");
  steps.replaceChildren();
  if (!view.routes.length) {
    const text = document.createElement("p");
    text.className = "empty";
    text.textContent = opened.submission?.proposal?.status === "no_candidate" ? "ソルバーから候補が返りませんでした。"
      : opened.submission ? "取引を行わない計画です。" : "取引計画のJSONを開くと経路を表示します。";
    steps.append(text);
  }
  view.routes.forEach((route, index) => {
    if (selected >= 0 && index !== selected) return;
    const card = document.createElement("article");
    card.className = "route";
    const title = document.createElement("h3");
    title.textContent = `経路 ${index + 1}`;
    const items = document.createElement("ol");
    for (const hop of route) {
      const item = document.createElement("li");
      const heading = document.createElement("div");
      heading.className = "hop";
      const pair = document.createElement("strong");
      pair.textContent = `${tokenName(hop.tokenIn)} → ${tokenName(hop.out)}`;
      const venue = document.createElement("span");
      venue.className = "venue";
      venue.textContent = `${kinds[hop.pool.kind]} · プール ${hop.pool.id}`;
      const input = document.createElement("p");
      input.className = "amount";
      input.textContent = `入力 ${number.format(hop.input)}`;
      heading.append(pair, venue);
      item.append(heading, input);
      items.append(item);
    }
    card.append(title, items);
    steps.append(card);
  });
}

const canvas = byId("network");
const brush = canvas.getContext("2d");

function draw() {
  if (!view) return;
  const { width, height } = canvas.parentElement.getBoundingClientRect();
  const pixelRatio = window.devicePixelRatio || 1;
  canvas.width = Math.round(width * pixelRatio);
  canvas.height = Math.round(height * pixelRatio);
  brush.scale(pixelRatio, pixelRatio);
  brush.fillStyle = "#16273a";
  for (let x = 16; x < width; x += 20) {
    for (let y = 16; y < height; y += 20) brush.fillRect(x, y, 1.2, 1.2);
  }
  const { market, routes } = view;
  const active = new Map((selected < 0 ? routes.flat() : routes[selected]).map((hop) => [hop.pool.id, hop]));
  const objective = market.objective;
  const source = objective?.token_in ?? objective?.token;
  const dest = objective?.token_out;
  const all = new Set(market.pools.flatMap((pool) => pool.tokens));
  const focus = [source, dest, ...Array.from(active.values()).flatMap((hop) => hop.pool.tokens)];
  const visible = [...new Set([...focus, ...all].filter((token) => token !== undefined))].slice(0, 24);
  const positions = new Map();
  if (source !== undefined) positions.set(source, [width * .17, height * .5]);
  if (dest !== undefined && dest !== source) positions.set(dest, [width * .83, height * .5]);
  const middle = visible.filter((token) => !positions.has(token));
  if (middle.length === 1 && positions.size > 0) {
    positions.set(middle[0], [width * .5, height * .22]);
  } else {
    middle.forEach((token, index) => {
      const angle = (index / middle.length) * Math.PI * 2 - Math.PI / 2;
      positions.set(token, [width / 2 + Math.cos(angle) * width * .27, height / 2 + Math.sin(angle) * height * .32]);
    });
  }
  const bundles = new Map();
  for (const pool of market.pools) {
    if (!pool.tokens.every((token) => positions.has(token))) continue;
    const key = [...pool.tokens].sort((a, b) => a - b).join("/");
    if (!bundles.has(key)) bundles.set(key, []);
    bundles.get(key).push(pool);
  }
  const painted = new Set();
  for (const marked of [false, true]) {
    for (const family of bundles.values()) {
      const shown = family.filter((pool) => active.has(pool.id)).concat(family.filter((pool) => !active.has(pool.id)).slice(0, 8));
      shown.forEach((pool, index) => {
        if (active.has(pool.id) !== marked) return;
        painted.add(pool.id);
        const [a, b] = [...pool.tokens].sort((x, y) => x - y);
        const [ax, ay] = positions.get(a);
        const [bx, by] = positions.get(b);
        const length = Math.hypot(bx - ax, by - ay) || 1;
        const bend = (index - (shown.length - 1) / 2) * 24;
        const cx = (ax + bx) / 2 + (ay - by) * bend / length;
        const cy = (ay + by) / 2 + (bx - ax) * bend / length;
        brush.beginPath();
        brush.strokeStyle = marked ? "#58edbd" : "#395571";
        brush.lineWidth = marked ? 3 : 1.5;
        brush.setLineDash(lineStyles[pool.kind] ?? []);
        brush.moveTo(ax, ay);
        brush.quadraticCurveTo(cx, cy, bx, by);
        brush.stroke();
        if (marked) {
          const fromFirst = active.get(pool.id).tokenIn === a;
          const t = fromFirst ? .68 : .32;
          const before = 1 - t;
          const x = before * before * ax + 2 * before * t * cx + t * t * bx;
          const y = before * before * ay + 2 * before * t * cy + t * t * by;
          const angle = Math.atan2(before * (cy - ay) + t * (by - cy), before * (cx - ax) + t * (bx - cx)) + (fromFirst ? 0 : Math.PI);
          brush.fillStyle = "#58edbd";
          brush.beginPath();
          brush.moveTo(x, y);
          brush.lineTo(x - 10 * Math.cos(angle - .48), y - 10 * Math.sin(angle - .48));
          brush.lineTo(x - 10 * Math.cos(angle + .48), y - 10 * Math.sin(angle + .48));
          brush.closePath();
          brush.fill();
        }
      });
    }
  }
  brush.setLineDash([]);
  brush.textAlign = "center";
  brush.textBaseline = "middle";
  for (const [token, [x, y]] of positions) {
    const anchor = token === source || token === dest;
    brush.beginPath();
    brush.fillStyle = anchor ? "#183d3d" : "#152a3d";
    brush.strokeStyle = anchor ? "#58edbd" : "#62819d";
    brush.lineWidth = anchor ? 2.3 : 1.5;
    brush.arc(x, y, anchor ? 27 : 22, 0, Math.PI * 2);
    brush.fill();
    brush.stroke();
    brush.fillStyle = "#edf7ff";
    brush.font = "600 13px system-ui, sans-serif";
    brush.fillText(tokenName(token), x, y, 44);
  }
  byId("market-info").textContent = painted.size === market.pools.length
    ? `${market.tokenCount} トークン · ${market.pools.length} プール`
    : `${painted.size} / ${market.pools.length} プールを表示`;
  canvas.setAttribute("aria-label", `${positions.size} トークンと ${painted.size} プールの市場グラフ`);
}

function report(error) {
  byId("error").textContent = error.message;
  byId("error").hidden = false;
}

byId("files").addEventListener("change", async (event) => {
  const files = Array.from(event.target.files);
  event.target.value = "";
  try {
    const items = await Promise.all(files.map(async (file) => ({ name: file.name, data: JSON.parse(await file.text()) })));
    let next = { ...opened };
    const bundle = items.find(({ data }) => data?.instance);
    const problem = items.find(({ data }) => data?.problem || data?.market);
    if (bundle) next = { ...bundle.data, name: bundle.name };
    else if (problem) next = { instance: problem.data, name: problem.name };
    for (const { data } of items) {
      if (data?.proposal) { next.submission = data; delete next.judgment; }
      else if (!data?.instance && !data?.problem && !data?.market && !data?.status) throw Error("対応するJSONが見つかりません");
    }
    const verdict = items.find(({ data }) => data?.status);
    if (verdict) next.judgment = verdict.data;
    show(next);
  } catch (error) { report(error); }
});

byId("demo").addEventListener("click", () => show(window.latticeDemo));
new ResizeObserver(draw).observe(canvas.parentElement);
show(window.latticeDemo);
