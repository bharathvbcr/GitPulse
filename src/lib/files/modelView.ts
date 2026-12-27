// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A 3D model on a WebGL2 canvas, turned by an orbiting camera. It draws shape
 * and vertex colours, nothing animated, and only when something changes.
 */
import type { DecodedModel } from "./assets";

/** Eye distance, in model radii, that fits the whole model at `FOCAL`. */
const FIT = 3.6;
/** 1 / tan(half of a 35 degree view). */
const FOCAL = 3.17;
const START = { yaw: 0.6, pitch: 0.35, zoom: 1 };
const MAX_PITCH = Math.PI / 2;
const MIN_ZOOM = 0.25;
const MAX_ZOOM = 12;

export interface Orbit {
  yaw: number;
  pitch: number;
  zoom: number;
}

export function turned(at: Orbit, yaw: number, pitch: number): Orbit {
  return {
    ...at,
    yaw: (at.yaw + yaw) % (2 * Math.PI),
    pitch: Math.min(MAX_PITCH, Math.max(-MAX_PITCH, at.pitch + pitch)),
  };
}

export function zoomed(at: Orbit, factor: number): Orbit {
  return { ...at, zoom: Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, at.zoom * factor)) };
}

/** The sphere around the model's bounding box, which the camera orbits. */
export function boundsOf(positions: Float32Array): {
  center: [number, number, number];
  radius: number;
} {
  const low = [Infinity, Infinity, Infinity];
  const high = [-Infinity, -Infinity, -Infinity];
  for (let i = 0; i < positions.length; i++) {
    const axis = i % 3;
    const value = positions[i];
    if (value < low[axis]) low[axis] = value;
    if (value > high[axis]) high[axis] = value;
  }
  if (positions.length === 0) return { center: [0, 0, 0], radius: 1 };
  const half = low.map((value, axis) => (high[axis] - value) / 2);
  return {
    center: [low[0] + half[0], low[1] + half[1], low[2] + half[2]],
    // A single point has no size; anything non-zero keeps the division sane.
    radius: Math.hypot(half[0], half[1], half[2]) || 1,
  };
}

/** Column-major rotation from model space to camera space. */
export function rotationOf(at: Orbit, zUp: boolean): Float32Array {
  const [cy, sy, cp, sp] = [Math.cos(at.yaw), Math.sin(at.yaw), Math.cos(at.pitch), Math.sin(at.pitch)];
  // Columns: where the model's right, up and front axes land.
  const x = [cy, sp * sy, -cp * sy];
  const y = [0, cp, sp];
  const z = [sy, -sp * cy, cp * cy];
  return new Float32Array(zUp ? [...x, ...z.map((v) => -v), ...y] : [...x, ...y, ...z]);
}

const VERTEX = `#version 300 es
layout(location = 0) in vec3 position;
layout(location = 1) in vec3 normal;
layout(location = 2) in vec4 color;
uniform mat3 rotation;
uniform vec3 center;
uniform float radius;
uniform float dist;
uniform vec2 focal;
out vec3 lit;
out vec3 shade;
void main() {
  vec3 p = rotation * ((position - center) / radius);
  float near = max(dist - 1.1, 0.02);
  float far = dist + 1.1;
  float depth = dist - p.z;
  lit = rotation * normal;
  shade = color.rgb;
  gl_Position = vec4(p.xy * focal, ((far + near) * depth - 2.0 * far * near) / (far - near), depth);
}`;

// Lit from the camera and on both sides: files disagree about which way a
// triangle faces, and a black half-model tells nobody anything. Short of full
// brightness, so a white model stands out from a white page.
const FRAGMENT = `#version 300 es
precision highp float;
in vec3 lit;
in vec3 shade;
out vec4 pixel;
void main() {
  float size = length(lit);
  float facing = size > 0.0 ? abs(dot(lit / size, normalize(vec3(0.3, 0.4, 0.87)))) : 1.0;
  pixel = vec4(shade * (0.25 + 0.55 * facing), 1.0);
}`;

export interface ModelView {
  rotate(yaw: number, pitch: number): void;
  zoom(factor: number): void;
  reset(): void;
  /** Size of the drawing in device pixels. */
  resize(width: number, height: number): void;
  dispose(): void;
}

/** Throws when this WebView has no WebGL2 or cannot build the program. */
export function createModelView(canvas: HTMLCanvasElement, model: DecodedModel): ModelView {
  const context = canvas.getContext("webgl2", {
    alpha: true,
    antialias: true,
    depth: true,
    powerPreference: "low-power",
  });
  if (!context) throw new Error("WebGL2 is not available");
  const gl = context;
  const lose = gl.getExtension("WEBGL_lose_context");
  const { center, radius } = boundsOf(model.positions);
  let orbit: Orbit = START;
  let frame = 0;
  let draw = () => {};

  function build() {
    const program = gl.createProgram();
    for (const [kind, source] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, FRAGMENT]] as const) {
      const shader = gl.createShader(kind);
      if (!shader) throw new Error("WebGL context lost");
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
      gl.deleteShader(shader);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(`model shader: ${gl.getProgramInfoLog(program) ?? "link failed"}`);
    }
    gl.useProgram(program);
    const attribute = (at: number, data: ArrayBufferView<ArrayBuffer>, size: number, type: number, unit: boolean) => {
      gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
      gl.bufferData(gl.ARRAY_BUFFER, data, gl.STATIC_DRAW);
      gl.enableVertexAttribArray(at);
      gl.vertexAttribPointer(at, size, type, unit, 0, 0);
    };
    attribute(0, model.positions, 3, gl.FLOAT, false);
    attribute(1, model.normals, 4, gl.BYTE, true);
    attribute(2, model.colors, 4, gl.UNSIGNED_BYTE, true);
    gl.enable(gl.DEPTH_TEST);
    gl.clearColor(0, 0, 0, 0);
    const at = (name: string) => gl.getUniformLocation(program, name);
    gl.uniform3f(at("center"), ...center);
    gl.uniform1f(at("radius"), radius);
    const [rotation, dist, focal] = [at("rotation"), at("dist"), at("focal")];
    draw = () => {
      const { width, height } = canvas;
      if (width === 0 || height === 0 || gl.isContextLost()) return;
      // Fits the shorter side, so a narrow pane does not crop the model.
      const short = Math.min(width, height);
      gl.viewport(0, 0, width, height);
      gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
      gl.uniformMatrix3fv(rotation, false, rotationOf(orbit, model.zUp));
      gl.uniform1f(dist, FIT);
      const scale = FOCAL * orbit.zoom;
      gl.uniform2f(focal, (scale * short) / width, (scale * short) / height);
      gl.drawArrays(gl.TRIANGLES, 0, model.positions.length / 3);
    };
  }

  function schedule() {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      draw();
    });
  }
  // The GPU can drop a context at any time; without this the canvas stays blank.
  const onLost = (event: Event) => event.preventDefault();
  const onRestored = () => {
    build();
    schedule();
  };

  build();
  canvas.addEventListener("webglcontextlost", onLost);
  canvas.addEventListener("webglcontextrestored", onRestored);

  const move = (next: Orbit) => {
    orbit = next;
    schedule();
  };
  return {
    rotate: (yaw, pitch) => move(turned(orbit, yaw, pitch)),
    zoom: (factor) => move(zoomed(orbit, factor)),
    reset: () => move(START),
    resize(width, height) {
      if (canvas.width === width && canvas.height === height) return;
      canvas.width = width;
      canvas.height = height;
      // Now, not next frame: resizing cleared the canvas.
      draw();
    },
    dispose() {
      cancelAnimationFrame(frame);
      canvas.removeEventListener("webglcontextlost", onLost);
      canvas.removeEventListener("webglcontextrestored", onRestored);
      // A page may hold only a few contexts, and collection is not prompt.
      lose?.loseContext();
    },
  };
}
