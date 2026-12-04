// The hero's lanes, drawn with WebGL: GitHub events travel as dots from their source into the one card, and a
// notification travels on from the card to the person who has to act. Lane geometry comes from the DOM, so the same
// shader draws the side-by-side layout and the stacked one on phones.

const MAX = 8;

const vertex = `
attribute vec2 aPos;
void main() { gl_Position = vec4(aPos, 0.0, 1.0); }
`;

const fragment = `
precision highp float;

uniform vec2 uRes;
uniform float uTime;
uniform float uDpr;
uniform float uFlow;
uniform vec3 uInk;
uniform int uCount;
uniform vec4 uA[${MAX}];   // start, first control
uniform vec4 uB[${MAX}];   // middle, second control
uniform vec4 uC[${MAX}];   // end, dot position along the lane (0..1), dot strength
uniform vec4 uD[${MAX}];   // dot colour, lane length in pixels

// Distance to a quadratic Bezier and the curve parameter of the closest point (after Inigo Quilez, MIT).
vec2 bezier(vec2 pos, vec2 A, vec2 B, vec2 C) {
  vec2 a = B - A;
  vec2 b = A - 2.0 * B + C;
  vec2 c = a * 2.0;
  vec2 d = A - pos;
  float kk = 1.0 / max(dot(b, b), 1e-4);
  float kx = kk * dot(a, b);
  float ky = kk * (2.0 * dot(a, a) + dot(d, b)) / 3.0;
  float kz = kk * dot(d, a);
  float p = ky - kx * kx;
  float q = kx * (2.0 * kx * kx - 3.0 * ky) + kz;
  float h = q * q + 4.0 * p * p * p;
  float res;
  float t;
  if (h >= 0.0) {
    h = sqrt(h);
    vec2 x = (vec2(h, -h) - q) / 2.0;
    vec2 uv = sign(x) * pow(abs(x), vec2(1.0 / 3.0));
    t = clamp(uv.x + uv.y - kx, 0.0, 1.0);
    vec2 r = d + (c + b * t) * t;
    res = dot(r, r);
  } else {
    float z = sqrt(-p);
    float v = acos(clamp(q / (p * z * 2.0), -1.0, 1.0)) / 3.0;
    float m = cos(v);
    float n = sin(v) * 1.732050808;
    vec3 tt = clamp(vec3(m + m, -n - m, n - m) * z - kx, 0.0, 1.0);
    vec2 rx = d + (c + b * tt.x) * tt.x;
    vec2 ry = d + (c + b * tt.y) * tt.y;
    float dx = dot(rx, rx);
    float dy = dot(ry, ry);
    if (dx < dy) { res = dx; t = tt.x; } else { res = dy; t = tt.y; }
  }
  return vec2(sqrt(res), t);
}

vec4 over(vec4 top, vec4 under) { return top + under * (1.0 - top.a); }

void main() {
  vec2 px = vec2(gl_FragCoord.x, uRes.y - gl_FragCoord.y);
  float w = uDpr;
  vec4 outc = vec4(0.0);
  for (int i = 0; i < ${MAX}; i++) {
    if (i >= uCount) break;
    vec2 s1 = bezier(px, uA[i].xy, uA[i].zw, uB[i].xy);
    vec2 s2 = bezier(px, uB[i].xy, uB[i].zw, uC[i].xy);
    float d = s1.x < s2.x ? s1.x : s2.x;
    float u = s1.x < s2.x ? s1.y * 0.5 : 0.5 + s2.y * 0.5;
    if (d > 40.0 * w) continue;
    float len = uD[i].w;

    // The lane: a hairline with a slow dash moving toward the card, so the direction reads at rest.
    float line = 1.0 - smoothstep(0.35 * w, 1.25 * w, d);
    float dash = 0.5 + 0.5 * sin(u * len / (9.0 * w) - uTime * 2.4 * uFlow);
    float laneA = line * (0.16 + 0.12 * dash);
    vec4 lane = vec4(uInk * laneA, laneA);

    // The event: a bright head with a fading trail behind it and a soft halo.
    float strength = uC[i].w;
    vec4 glow = vec4(0.0);
    if (strength > 0.0) {
      float behind = (uC[i].z - u) * len;
      float head = exp(-(d * d + behind * behind) / (2.0 * pow(4.5 * w, 2.0)));
      float trail = behind > 0.0 ? exp(-behind / (70.0 * w)) * (1.0 - smoothstep(0.6 * w, 2.4 * w, d)) : 0.0;
      float halo = exp(-length(vec2(d, behind)) / (11.0 * w)) * 0.45;
      float a = clamp((head + trail * 0.9 + halo) * strength, 0.0, 1.0);
      glow = vec4(uD[i].rgb * a, a);
    }
    outc = over(glow, over(lane, outc));
  }
  gl_FragColor = outc;
}
`;

type Lane = { a: [number, number]; c1: [number, number]; m: [number, number]; c2: [number, number]; e: [number, number]; length: number };
type Dot = { lane: number; start: number; duration: number; color: [number, number, number]; done: () => void; arrived: boolean };

function rgb(value: string): [number, number, number] {
  const n = value.match(/[\d.]+/g)?.map(Number) ?? [0, 0, 0];
  return [n[0] / 255, n[1] / 255, n[2] / 255];
}

// An S-curve from a to e in two quadratic halves that leave and arrive along the layout's main axis.
function sCurve(a: [number, number], e: [number, number], vertical: boolean): Lane {
  const m: [number, number] = [(a[0] + e[0]) / 2, (a[1] + e[1]) / 2];
  // A perfectly straight lane makes the Bezier degenerate, so keep a hair of curve.
  const bend = Math.abs(vertical ? a[0] - e[0] : a[1] - e[1]) < 1 ? 1 : 0;
  const c1: [number, number] = vertical ? [a[0] + bend, m[1]] : [m[0], a[1] + bend];
  const c2: [number, number] = vertical ? [e[0] - bend, m[1]] : [m[0], e[1] - bend];
  const length = Math.hypot(m[0] - a[0], m[1] - a[1]) * 1.12 + Math.hypot(e[0] - m[0], e[1] - m[1]) * 1.12;
  return { a, c1, m, c2, e, length };
}

export class StreamField {
  private gl: WebGLRenderingContext;
  private u: Record<string, WebGLUniformLocation | null> = {};
  private lanes: Lane[] = [];
  private dots: Dot[] = [];
  private ink: [number, number, number] = [0, 0, 0];
  private start = performance.now();
  private frame = 0;
  private running = false;
  private visible = false;
  readonly still = matchMedia("(prefers-reduced-motion: reduce)").matches;
  /** Lane endpoints in client coordinates; set by the caller on every layout. */
  private geometry: () => { from: DOMRect; to: DOMRect; vertical: boolean; spread: number }[] = () => [];

  static create(canvas: HTMLCanvasElement): StreamField | null {
    const gl = canvas.getContext("webgl", { antialias: false, premultipliedAlpha: true, alpha: true, powerPreference: "low-power" });
    if (!gl) return null;
    try {
      return new StreamField(canvas, gl);
    } catch {
      return null;
    }
  }

  private constructor(readonly canvas: HTMLCanvasElement, gl: WebGLRenderingContext) {
    this.gl = gl;
    const compile = (type: number, source: string) => {
      const shader = gl.createShader(type)!;
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(shader) ?? "shader");
      return shader;
    };
    const program = gl.createProgram()!;
    gl.attachShader(program, compile(gl.VERTEX_SHADER, vertex));
    gl.attachShader(program, compile(gl.FRAGMENT_SHADER, fragment));
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program) ?? "link");
    gl.useProgram(program);
    for (const name of ["uRes", "uTime", "uDpr", "uFlow", "uInk", "uCount", "uA", "uB", "uC", "uD"]) this.u[name] = gl.getUniformLocation(program, name);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const loc = gl.getAttribLocation(program, "aPos");
    gl.enableVertexAttribArray(loc);
    gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
    gl.clearColor(0, 0, 0, 0);

    new ResizeObserver(() => this.layout()).observe(canvas);
    new IntersectionObserver(([entry]) => { this.visible = entry.isIntersecting; this.loop(); }).observe(canvas);
    document.addEventListener("visibilitychange", () => this.loop());
    const recolor = () => { this.ink = rgb(getComputedStyle(canvas).color); this.draw(); };
    new MutationObserver(recolor).observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    matchMedia("(prefers-color-scheme: dark)").addEventListener("change", recolor);
    this.ink = rgb(getComputedStyle(canvas).color);
    canvas.dataset.ready = "";
  }

  /** Describe the lanes: each entry joins two elements' edges. Called again whenever the layout changes. */
  setGeometry(geometry: () => { from: DOMRect; to: DOMRect; vertical: boolean; spread: number }[]) {
    this.geometry = geometry;
    this.layout();
  }

  layout() {
    const ratio = Math.min(window.devicePixelRatio || 1, 2);
    const box = this.canvas.getBoundingClientRect();
    this.canvas.width = Math.max(1, Math.round(box.width * ratio));
    this.canvas.height = Math.max(1, Math.round(box.height * ratio));
    const at = (x: number, y: number): [number, number] => [(x - box.left) * ratio, (y - box.top) * ratio];
    this.lanes = this.geometry().slice(0, MAX).map(({ from, to, vertical, spread }) => {
      const a = vertical ? at(from.left + from.width / 2, from.bottom) : at(from.right, from.top + from.height / 2);
      const e = vertical ? at(to.left + to.width / 2 + spread, to.top) : at(to.left, to.top + to.height / 2 + spread);
      return sCurve(a, e, vertical);
    });
    this.draw();
  }

  /** Send an event dot along a lane; resolves when it arrives. Under reduced motion it arrives at once. */
  send(lane: number, color: string, duration = 950): Promise<void> {
    if (this.still || !this.running) return Promise.resolve();
    return new Promise((done) => {
      this.dots = this.dots.filter((dot) => dot.lane !== lane);
      this.dots.push({ lane, start: performance.now(), duration, color: rgb(color), done, arrived: false });
    });
  }

  private loop() {
    const should = this.visible && !this.still && document.visibilityState === "visible";
    if (should && !this.running) {
      this.running = true;
      this.frame = requestAnimationFrame(this.tick);
    } else if (!should && this.running) {
      this.running = false;
      cancelAnimationFrame(this.frame);
      for (const dot of this.dots) dot.done();
      this.dots = [];
    }
    if (!should) this.draw();
  }

  private tick = () => {
    if (!this.running) return;
    this.draw();
    this.frame = requestAnimationFrame(this.tick);
  };

  draw() {
    const gl = this.gl;
    const now = performance.now();
    const A = new Float32Array(MAX * 4);
    const B = new Float32Array(MAX * 4);
    const C = new Float32Array(MAX * 4);
    const D = new Float32Array(MAX * 4);
    this.lanes.forEach((lane, i) => {
      A.set([...lane.a, ...lane.c1], i * 4);
      B.set([...lane.m, ...lane.c2], i * 4);
      C.set([...lane.e, 0, 0], i * 4);
      D.set([0, 0, 0, lane.length], i * 4);
    });
    for (const dot of this.dots) {
      const t = Math.min(1, (now - dot.start) / dot.duration);
      // Ease in and out, then let the trail run into the card before the dot fades.
      const eased = t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2;
      const fade = t < 1 ? 1 : Math.max(0, 1 - (now - dot.start - dot.duration) / 350);
      C[dot.lane * 4 + 2] = eased * 1.04;
      C[dot.lane * 4 + 3] = fade;
      D.set(dot.color, dot.lane * 4);
      if (t >= 1 && !dot.arrived) {
        dot.arrived = true;
        dot.done();
      }
    }
    this.dots = this.dots.filter((dot) => now - dot.start < dot.duration + 360);
    gl.viewport(0, 0, this.canvas.width, this.canvas.height);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.uniform2f(this.u.uRes, this.canvas.width, this.canvas.height);
    gl.uniform1f(this.u.uTime, this.still ? 0 : (now - this.start) / 1000);
    gl.uniform1f(this.u.uDpr, Math.min(window.devicePixelRatio || 1, 2));
    gl.uniform1f(this.u.uFlow, this.still ? 0 : 1);
    gl.uniform3f(this.u.uInk, ...this.ink);
    gl.uniform1i(this.u.uCount, this.lanes.length);
    gl.uniform4fv(this.u.uA, A);
    gl.uniform4fv(this.u.uB, B);
    gl.uniform4fv(this.u.uC, C);
    gl.uniform4fv(this.u.uD, D);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }
}
