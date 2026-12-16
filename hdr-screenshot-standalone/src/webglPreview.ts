/** WebGL2 preview: HDR RGBA16F + low-res shadow/highlight R8 masks.
 * Textures are uploaded once per sample; sliders only update uniforms. */

export interface PreviewTexture {
  id: number;
  w: number;
  h: number;
  white: number;
  hdr: Uint16Array;
  shadowW: number;
  shadowH: number;
  shadow: Uint8Array;
  highW: number;
  highH: number;
  high: Uint8Array;
}

export interface PreviewParams {
  ev: number;
  shadows: number;
  highlights: number;
  contrast: number;
  saturation: number;
}

const VS = `#version 300 es
layout(location=0) in vec2 a_pos;
out vec2 v_uv;
void main() {
  v_uv = vec2(a_pos.x * 0.5 + 0.5, 0.5 - a_pos.y * 0.5);
  gl_Position = vec4(a_pos, 0.0, 1.0);
}`;

const FS = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_hdr;
uniform sampler2D u_shadow;
uniform sampler2D u_high;
uniform float u_white;
uniform float u_ev;
uniform float u_shadows;
uniform float u_highlights;
uniform float u_contrast;
uniform float u_saturation;

const float MID_GRAY = 0.18;

vec3 aces(vec3 x) {
  x = max(x, vec3(0.0));
  vec3 y = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
  return clamp(y / 0.8046995, 0.0, 1.0);
}

// WebGL GLSL 没有内置 srgb()；预览显示链需要与后端 encode::oetf_srgb 一致。
vec3 srgb(vec3 c) {
  c = clamp(c, 0.0, 1.0);
  vec3 lo = c * 12.92;
  vec3 hi = 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055;
  return mix(lo, hi, step(vec3(0.0031308), c));
}

void main() {
  vec3 rgb = texture(u_hdr, v_uv).rgb * exp2(u_ev);
  float ws = texture(u_shadow, v_uv).r;
  float wh = texture(u_high, v_uv).r;
  float stops = u_shadows * ws + u_highlights * wh;
  rgb *= exp2(stops) * u_white;
  vec3 c = aces(rgb);
  float l = dot(c, vec3(0.2126, 0.7152, 0.0722));
  c = u_contrast * (u_saturation * c + (1.0 - u_saturation) * l)
      + 0.5 * (1.0 - u_contrast);
  outColor = vec4(srgb(c), 1.0);
}`;

export function parseTexturePacket(buf: ArrayBuffer): PreviewTexture[] {
  const dv = new DataView(buf);
  if (buf.byteLength < 8 || dv.getUint32(0, true) !== 0x32475650) return [];
  const count = dv.getUint32(4, true);
  const out: PreviewTexture[] = [];
  let off = 8;
  for (let i = 0; i < count; i++) {
    if (off + 48 > buf.byteLength) break;
    const id = Number(dv.getBigInt64(off, true));
    const w = dv.getUint32(off + 8, true);
    const h = dv.getUint32(off + 12, true);
    const white = dv.getFloat32(off + 16, true);
    const hdrLen = dv.getUint32(off + 20, true);
    const sw = dv.getUint32(off + 24, true);
    const sh = dv.getUint32(off + 28, true);
    const slen = dv.getUint32(off + 32, true);
    const hw = dv.getUint32(off + 36, true);
    const hh = dv.getUint32(off + 40, true);
    const hlen = dv.getUint32(off + 44, true);
    off += 48;
    if (off + hdrLen + slen + hlen > buf.byteLength) break;
    const hdr = new Uint16Array(buf, off, hdrLen / 2);
    off += hdrLen;
    const shadow = new Uint8Array(buf, off, slen);
    off += slen;
    const high = new Uint8Array(buf, off, hlen);
    off += hlen;
    out.push({
      id, w, h, white, hdr,
      shadowW: sw, shadowH: sh, shadow,
      highW: hw, highH: hh, high,
    });
  }
  return out;
}

export class PreviewGL {
  readonly gl: WebGL2RenderingContext;
  private program: WebGLProgram;
  private hdrTex: WebGLTexture;
  private shadowTex: WebGLTexture;
  private highTex: WebGLTexture;
  private vao: WebGLVertexArrayObject;
  private texture: PreviewTexture | null = null;
  private uniforms: Record<string, WebGLUniformLocation | null>;

  constructor(canvas: HTMLCanvasElement) {
    const gl = canvas.getContext("webgl2", {
      alpha: false,
      antialias: false,
      depth: false,
      stencil: false,
      premultipliedAlpha: false,
    });
    if (!gl) throw new Error("WebGL2 不可用");
    this.gl = gl;
    this.program = this.createProgram();
    this.hdrTex = this.createTexture();
    this.shadowTex = this.createTexture();
    this.highTex = this.createTexture();
    const vao = gl.createVertexArray();
    if (!vao) throw new Error("createVertexArray 失败");
    this.vao = vao;
    gl.bindVertexArray(vao);
    const buf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.bufferData(
      gl.ARRAY_BUFFER,
      new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]),
      gl.STATIC_DRAW
    );
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    gl.bindVertexArray(null);
    this.uniforms = {};
    for (const name of [
      "u_hdr", "u_shadow", "u_high", "u_white", "u_ev",
      "u_shadows", "u_highlights", "u_contrast", "u_saturation",
    ]) {
      this.uniforms[name] = gl.getUniformLocation(this.program, name);
    }
  }

  private createProgram(): WebGLProgram {
    const gl = this.gl;
    const compile = (type: number, src: string) => {
      const s = gl.createShader(type);
      if (!s) throw new Error("createShader 失败");
      gl.shaderSource(s, src);
      gl.compileShader(s);
      if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) {
        throw new Error(`shader: ${gl.getShaderInfoLog(s)}`);
      }
      return s;
    };
    const p = gl.createProgram();
    if (!p) throw new Error("createProgram 失败");
    gl.attachShader(p, compile(gl.VERTEX_SHADER, VS));
    gl.attachShader(p, compile(gl.FRAGMENT_SHADER, FS));
    gl.linkProgram(p);
    if (!gl.getProgramParameter(p, gl.LINK_STATUS)) {
      throw new Error(`link: ${gl.getProgramInfoLog(p)}`);
    }
    return p;
  }

  private createTexture(): WebGLTexture {
    const t = this.gl.createTexture();
    if (!t) throw new Error("createTexture 失败");
    return t;
  }

  upload(texture: PreviewTexture) {
    const gl = this.gl;
    this.texture = texture;
    gl.bindTexture(gl.TEXTURE_2D, this.hdrTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texImage2D(
      gl.TEXTURE_2D, 0, gl.RGBA16F, texture.w, texture.h, 0,
      gl.RGBA, gl.HALF_FLOAT, texture.hdr
    );
    this.uploadMask(this.shadowTex, texture.shadowW, texture.shadowH, texture.shadow);
    this.uploadMask(this.highTex, texture.highW, texture.highH, texture.high);
  }

  private uploadMask(tex: WebGLTexture, w: number, h: number, data: Uint8Array) {
    const gl = this.gl;
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.R8, w, h, 0, gl.RED, gl.UNSIGNED_BYTE, data);
  }

  render(params: PreviewParams) {
    const t = this.texture;
    if (!t) return;
    const gl = this.gl;
    gl.viewport(0, 0, t.w, t.h);
    gl.useProgram(this.program);
    gl.bindVertexArray(this.vao);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.hdrTex);
    gl.uniform1i(this.uniforms.u_hdr, 0);
    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, this.shadowTex);
    gl.uniform1i(this.uniforms.u_shadow, 1);
    gl.activeTexture(gl.TEXTURE2);
    gl.bindTexture(gl.TEXTURE_2D, this.highTex);
    gl.uniform1i(this.uniforms.u_high, 2);
    gl.uniform1f(this.uniforms.u_white, t.white);
    gl.uniform1f(this.uniforms.u_ev, params.ev);
    gl.uniform1f(this.uniforms.u_shadows, params.shadows);
    gl.uniform1f(this.uniforms.u_highlights, params.highlights);
    gl.uniform1f(this.uniforms.u_contrast, params.contrast);
    gl.uniform1f(this.uniforms.u_saturation, params.saturation);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    gl.bindVertexArray(null);
  }
}
