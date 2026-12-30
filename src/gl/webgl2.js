// WebGL2RenderingContext over the addon's GL functions (native/src/webgl.rs), for expo-gl's
// GLView (§11.9). The GL context lives on this (the app) thread; this class handles what WebGL
// adds over OpenGL ES 3: the API overloads, objects in place of names, typed results of
// getParameter, the extensions, and the drawing buffer as the null framebuffer.
import native from '../native.js'
import { GL } from './constants.js'

// The context current on this thread; a call into another context makes that one current.
let current = 0

// The functions of a destroyed context: every call does nothing and returns undefined.
const LOST = new Proxy({}, { get: () => () => undefined })

class WebGLObject {
  constructor(id) {
    this._id = id
    this._deleted = false
  }
}
export class WebGLBuffer extends WebGLObject {}
export class WebGLTexture extends WebGLObject {}
export class WebGLFramebuffer extends WebGLObject {}
export class WebGLRenderbuffer extends WebGLObject {}
export class WebGLVertexArrayObject extends WebGLObject {}
export class WebGLSampler extends WebGLObject {}
export class WebGLQuery extends WebGLObject {}
export class WebGLTransformFeedback extends WebGLObject {}
export class WebGLProgram extends WebGLObject {}
export class WebGLShader extends WebGLObject {
  constructor(id, type) {
    super(id)
    this._type = type
  }
}
export class WebGLSync extends WebGLObject {}
export class WebGLUniformLocation {
  constructor(program, location) {
    this._program = program
    this._location = location
  }
}
export class WebGLActiveInfo {
  constructor({ size, type, name }) {
    this.size = size
    this.type = type
    this.name = name
  }
}
export class WebGLShaderPrecisionFormat {
  constructor([rangeMin, rangeMax, precision]) {
    this.rangeMin = rangeMin
    this.rangeMax = rangeMax
    this.precision = precision
  }
}

const KIND = { buffer: 1, texture: 2, framebuffer: 3, renderbuffer: 4, vertexArray: 5 }
const KIND_SAMPLER = 6
const KIND_QUERY = 7
const KIND_TRANSFORM_FEEDBACK = 8
const KIND_PROGRAM = 9
const KIND_SHADER = 10

const id = (o) => (o ? o._id : 0)

// getParameter result types (anything else is one integer).
const STRING_PARAMS = new Set([GL.VENDOR, GL.RENDERER, GL.VERSION, GL.SHADING_LANGUAGE_VERSION])
const BOOL_PARAMS = new Set([
  GL.BLEND,
  GL.CULL_FACE,
  GL.DEPTH_TEST,
  GL.DITHER,
  GL.POLYGON_OFFSET_FILL,
  GL.SAMPLE_ALPHA_TO_COVERAGE,
  GL.SAMPLE_COVERAGE,
  GL.SCISSOR_TEST,
  GL.STENCIL_TEST,
  GL.RASTERIZER_DISCARD,
  GL.DEPTH_WRITEMASK,
  GL.SAMPLE_COVERAGE_INVERT,
  GL.TRANSFORM_FEEDBACK_ACTIVE,
  GL.TRANSFORM_FEEDBACK_PAUSED,
])
const FLOAT_ARRAY_PARAMS = {
  [GL.ALIASED_LINE_WIDTH_RANGE]: 2,
  [GL.ALIASED_POINT_SIZE_RANGE]: 2,
  [GL.BLEND_COLOR]: 4,
  [GL.COLOR_CLEAR_VALUE]: 4,
  [GL.DEPTH_RANGE]: 2,
}
const FLOAT_PARAMS = new Set([
  GL.DEPTH_CLEAR_VALUE,
  GL.LINE_WIDTH,
  GL.POLYGON_OFFSET_FACTOR,
  GL.POLYGON_OFFSET_UNITS,
  GL.SAMPLE_COVERAGE_VALUE,
  GL.MAX_TEXTURE_LOD_BIAS,
])
const INT_ARRAY_PARAMS = {
  [GL.MAX_VIEWPORT_DIMS]: 2,
  [GL.SCISSOR_BOX]: 4,
  [GL.VIEWPORT]: 4,
}
// Parameters that name an object, with the object kind.
const OBJECT_PARAMS = {
  [GL.ARRAY_BUFFER_BINDING]: 'buffer',
  [GL.ELEMENT_ARRAY_BUFFER_BINDING]: 'buffer',
  [GL.COPY_READ_BUFFER_BINDING]: 'buffer',
  [GL.COPY_WRITE_BUFFER_BINDING]: 'buffer',
  [GL.PIXEL_PACK_BUFFER_BINDING]: 'buffer',
  [GL.PIXEL_UNPACK_BUFFER_BINDING]: 'buffer',
  [GL.TRANSFORM_FEEDBACK_BUFFER_BINDING]: 'buffer',
  [GL.UNIFORM_BUFFER_BINDING]: 'buffer',
  [GL.CURRENT_PROGRAM]: 'program',
  [GL.FRAMEBUFFER_BINDING]: 'framebuffer',
  [GL.READ_FRAMEBUFFER_BINDING]: 'framebuffer',
  [GL.RENDERBUFFER_BINDING]: 'renderbuffer',
  [GL.TEXTURE_BINDING_2D]: 'texture',
  [GL.TEXTURE_BINDING_CUBE_MAP]: 'texture',
  [GL.TEXTURE_BINDING_3D]: 'texture',
  [GL.TEXTURE_BINDING_2D_ARRAY]: 'texture',
  [GL.VERTEX_ARRAY_BINDING]: 'vertexArray',
  [GL.SAMPLER_BINDING]: 'sampler',
  [GL.TRANSFORM_FEEDBACK_BINDING]: 'transformFeedback',
}

// Uniform types and their component counts, for getUniform.
const UNIFORM_SHAPE = {
  [GL.FLOAT]: [1, 1],
  [GL.FLOAT_VEC2]: [1, 2],
  [GL.FLOAT_VEC3]: [1, 3],
  [GL.FLOAT_VEC4]: [1, 4],
  [GL.FLOAT_MAT2]: [1, 4],
  [GL.FLOAT_MAT3]: [1, 9],
  [GL.FLOAT_MAT4]: [1, 16],
  [GL.FLOAT_MAT2x3]: [1, 6],
  [GL.FLOAT_MAT2x4]: [1, 8],
  [GL.FLOAT_MAT3x2]: [1, 6],
  [GL.FLOAT_MAT3x4]: [1, 12],
  [GL.FLOAT_MAT4x2]: [1, 8],
  [GL.FLOAT_MAT4x3]: [1, 12],
  [GL.INT]: [2, 1],
  [GL.INT_VEC2]: [2, 2],
  [GL.INT_VEC3]: [2, 3],
  [GL.INT_VEC4]: [2, 4],
  [GL.BOOL]: [2, 1],
  [GL.BOOL_VEC2]: [2, 2],
  [GL.BOOL_VEC3]: [2, 3],
  [GL.BOOL_VEC4]: [2, 4],
  [GL.UNSIGNED_INT]: [3, 1],
  [GL.UNSIGNED_INT_VEC2]: [3, 2],
  [GL.UNSIGNED_INT_VEC3]: [3, 3],
  [GL.UNSIGNED_INT_VEC4]: [3, 4],
}

const bytesOf = (view) =>
  view instanceof Uint8Array ? view : new Uint8Array(view.buffer, view.byteOffset, view.byteLength)

// A typed array view (or an array) from offset/length in elements, as WebGL 2's overloads.
const slice = (data, offset, length) => {
  if (!offset && !length) return data
  return data.subarray(offset || 0, length ? (offset || 0) + length : undefined)
}

const asFloat32 = (v, offset, length) =>
  slice(v instanceof Float32Array ? v : new Float32Array(v), offset, length)
const asInt32 = (v, offset, length) =>
  slice(v instanceof Int32Array ? v : new Int32Array(v), offset, length)
const asUint32 = (v, offset, length) =>
  slice(v instanceof Uint32Array ? v : new Uint32Array(v), offset, length)

// Pixels of a texture source: an ImageBitmap or image of src/gl/images.js, ImageData, or a
// canvas (three's fallback canvases have no pixels: they upload as transparent).
const sourcePixels = (source, format) => {
  const w = source.width | 0
  const h = source.height | 0
  let rgba = source._rgba ?? (source.data instanceof Uint8ClampedArray ? source.data : null)
  if (!rgba) rgba = new Uint8Array(w * h * 4)
  let data = bytesOf(rgba)
  if (format === GL.RGB || format === GL.RGB_INTEGER) {
    const rgb = new Uint8Array(w * h * 3)
    for (let i = 0, j = 0; i < data.length; i += 4, j += 3) {
      rgb[j] = data[i]
      rgb[j + 1] = data[i + 1]
      rgb[j + 2] = data[i + 2]
    }
    data = rgb
  } else if (format === GL.RED || format === GL.LUMINANCE || format === GL.ALPHA) {
    const one = new Uint8Array(w * h)
    const ch = format === GL.ALPHA ? 3 : 0
    for (let i = 0, j = 0; i < data.length; i += 4, j++) one[j] = data[i + ch]
    data = one
  }
  // An ImageBitmap carries its own orientation and alpha (WebGL ignores UNPACK_FLIP_Y and
  // UNPACK_PREMULTIPLY_ALPHA for it); for an image element they apply.
  return { w, h, data, image: !!source._isBitmap }
}

const isSource = (v) =>
  v != null && typeof v === 'object' && !ArrayBuffer.isView(v) && typeof v.width === 'number'

export class WebGL2RenderingContext {
  constructor(contextId, canvas, attributes) {
    this._id = contextId
    this._n = native
    this.canvas = canvas
    this._attributes = attributes
    this._objects = {
      buffer: new Map(),
      texture: new Map(),
      framebuffer: new Map(),
      renderbuffer: new Map(),
      vertexArray: new Map(),
      sampler: new Map(),
      transformFeedback: new Map(),
      program: new Map(),
    }
    this._use()
    this._defaultFramebuffer = this._n.glDefaultFramebuffer()
    this._gles = this._n.glIsGles()
    this._glExtensions = new Set(this._n.glExtensions())
    this._extensions = {}
    this._flipY = false
    this._premultiply = false
    this._lost = false
    this.drawingBufferColorSpace = 'srgb'
    this.unpackColorSpace = 'srgb'
  }

  _use() {
    if (current !== this._id) {
      this._n.glMakeCurrent(this._id)
      current = this._id
    }
    if (this._pendingSize) {
      const [width, height] = this._pendingSize
      this._pendingSize = null
      this._n.glResize(width, height)
    }
  }

  // expo-gl: show the frame drawn since the last call.
  endFrameEXP() {
    this._use()
    this._n.glEndFrame()
  }

  // A new drawing buffer size (the canvas stand-in, src/components/glview.js). It applies at the
  // next call, so a width and a height change make one new buffer.
  _requestSize(width, height) {
    this._pendingSize = [width, height]
  }

  // The context attributes the app asks for (three: canvas.getContext('webgl2', attributes)).
  // Only `alpha` can still change once the context exists.
  _setAttributes(attributes = {}) {
    if (attributes.alpha === undefined || attributes.alpha === this._attributes.alpha) return
    this._attributes = { ...this._attributes, alpha: !!attributes.alpha }
    this._use()
    this._n.glSetAlpha(!!attributes.alpha)
  }

  // After this, calls do nothing, as on a lost WebGL context: R3F and three dispose their
  // objects after the view is gone.
  _destroy() {
    if (this._lost) return
    native.glDestroy(this._id)
    if (current === this._id) current = 0
    this._lost = true
    this._n = LOST
  }

  get drawingBufferWidth() {
    if (this._lost) return 0
    this._use()
    return this._n.glDrawingBufferSize()[0]
  }

  get drawingBufferHeight() {
    if (this._lost) return 0
    this._use()
    return this._n.glDrawingBufferSize()[1]
  }

  getContextAttributes() {
    return this._lost ? null : { ...this._attributes }
  }

  isContextLost() {
    return this._lost
  }

  // --- objects ---------------------------------------------------------------------------

  _create(kind, Type) {
    this._use()
    const n = this._n.glCreateObject(KIND[kind])
    if (!n) return null
    const o = new Type(n)
    this._objects[kind].set(n, o)
    return o
  }

  _delete(kind, o) {
    if (!o || o._deleted) return
    this._use()
    this._n.glDeleteObject(KIND[kind], o._id)
    o._deleted = true
    this._objects[kind].delete(o._id)
  }

  createBuffer() {
    return this._create('buffer', WebGLBuffer)
  }
  createTexture() {
    return this._create('texture', WebGLTexture)
  }
  createFramebuffer() {
    return this._create('framebuffer', WebGLFramebuffer)
  }
  createRenderbuffer() {
    return this._create('renderbuffer', WebGLRenderbuffer)
  }
  createVertexArray() {
    return this._create('vertexArray', WebGLVertexArrayObject)
  }
  deleteBuffer(o) {
    this._delete('buffer', o)
  }
  deleteTexture(o) {
    this._delete('texture', o)
  }
  deleteFramebuffer(o) {
    this._delete('framebuffer', o)
  }
  deleteRenderbuffer(o) {
    this._delete('renderbuffer', o)
  }
  deleteVertexArray(o) {
    this._delete('vertexArray', o)
  }
  isBuffer(o) {
    this._use()
    return !!o && this._n.glIsObject(1, o._id)
  }
  isTexture(o) {
    this._use()
    return !!o && this._n.glIsObject(2, o._id)
  }
  isFramebuffer(o) {
    this._use()
    return !!o && this._n.glIsObject(3, o._id)
  }
  isRenderbuffer(o) {
    this._use()
    return !!o && this._n.glIsObject(4, o._id)
  }
  isVertexArray(o) {
    return !!o && !o._deleted
  }

  createSampler() {
    this._use()
    const o = new WebGLSampler(this._n.glCreateObject(KIND_SAMPLER))
    this._objects.sampler.set(o._id, o)
    return o
  }
  deleteSampler(o) {
    if (!o || o._deleted) return
    this._use()
    this._n.glDeleteObject(KIND_SAMPLER, o._id)
    o._deleted = true
  }
  isSampler(o) {
    return !!o && !o._deleted
  }
  createQuery() {
    this._use()
    return new WebGLQuery(this._n.glCreateObject(KIND_QUERY))
  }
  deleteQuery(o) {
    if (!o || o._deleted) return
    this._use()
    this._n.glDeleteObject(KIND_QUERY, o._id)
    o._deleted = true
  }
  isQuery(o) {
    return !!o && !o._deleted
  }
  createTransformFeedback() {
    this._use()
    const o = new WebGLTransformFeedback(this._n.glCreateObject(KIND_TRANSFORM_FEEDBACK))
    this._objects.transformFeedback.set(o._id, o)
    return o
  }
  deleteTransformFeedback(o) {
    if (!o || o._deleted) return
    this._use()
    this._n.glDeleteObject(KIND_TRANSFORM_FEEDBACK, o._id)
    o._deleted = true
  }
  isTransformFeedback(o) {
    this._use()
    return !!o && this._n.glIsObject(KIND_TRANSFORM_FEEDBACK, o._id)
  }

  createProgram() {
    this._use()
    const o = new WebGLProgram(this._n.glCreateObject(KIND_PROGRAM))
    this._objects.program.set(o._id, o)
    return o
  }
  deleteProgram(o) {
    if (!o || o._deleted) return
    this._use()
    this._n.glDeleteObject(KIND_PROGRAM, o._id)
    o._deleted = true
    this._objects.program.delete(o._id)
  }
  isProgram(o) {
    this._use()
    return !!o && this._n.glIsObject(KIND_PROGRAM, o._id)
  }
  createShader(type) {
    this._use()
    const n = this._n.glCreateShader(type)
    return n ? new WebGLShader(n, type) : null
  }
  deleteShader(o) {
    if (!o || o._deleted) return
    this._use()
    this._n.glDeleteObject(KIND_SHADER, o._id)
    o._deleted = true
  }
  isShader(o) {
    this._use()
    return !!o && this._n.glIsObject(KIND_SHADER, o._id)
  }

  // --- bindings ----------------------------------------------------------------------------

  bindBuffer(target, buffer) {
    this._use()
    this._n.glBindBuffer(target, id(buffer))
  }
  bindBufferBase(target, index, buffer) {
    this._use()
    this._n.glBindBufferBase(target, index, id(buffer))
  }
  bindBufferRange(target, index, buffer, offset, size) {
    this._use()
    this._n.glBindBufferRange(target, index, id(buffer), offset, size)
  }
  bindTexture(target, texture) {
    this._use()
    this._n.glBindTexture(target, id(texture))
  }
  bindFramebuffer(target, framebuffer) {
    this._use()
    this._n.glBindFramebuffer(target, id(framebuffer))
  }
  bindRenderbuffer(target, renderbuffer) {
    this._use()
    this._n.glBindRenderbuffer(target, id(renderbuffer))
  }
  bindVertexArray(vao) {
    this._use()
    this._n.glBindVertexArray(id(vao))
  }
  bindSampler(unit, sampler) {
    this._use()
    this._n.glBindSampler(unit, id(sampler))
  }
  bindTransformFeedback(target, tf) {
    this._use()
    this._n.glBindTransformFeedback(target, id(tf))
  }
  useProgram(program) {
    this._use()
    this._n.glUseProgram(id(program))
  }
  activeTexture(unit) {
    this._use()
    this._n.glActiveTexture(unit)
  }

  // --- state -------------------------------------------------------------------------------

  enable(cap) {
    this._use()
    this._n.glEnable(cap)
  }
  disable(cap) {
    this._use()
    this._n.glDisable(cap)
  }
  isEnabled(cap) {
    this._use()
    return this._n.glIsEnabled(cap)
  }
  viewport(x, y, w, h) {
    this._use()
    this._n.glViewport(x | 0, y | 0, w | 0, h | 0)
  }
  scissor(x, y, w, h) {
    this._use()
    this._n.glScissor(x | 0, y | 0, w | 0, h | 0)
  }
  clearColor(r, g, b, a) {
    this._use()
    this._n.glClearColor(r, g, b, a)
  }
  clearDepth(d) {
    this._use()
    this._n.glClearDepth(d)
  }
  clearStencil(s) {
    this._use()
    this._n.glClearStencil(s | 0)
  }
  clear(mask) {
    this._use()
    this._n.glClear(mask >>> 0)
  }
  colorMask(r, g, b, a) {
    this._use()
    this._n.glColorMask(!!r, !!g, !!b, !!a)
  }
  depthMask(flag) {
    this._use()
    this._n.glDepthMask(!!flag)
  }
  depthFunc(func) {
    this._use()
    this._n.glDepthFunc(func)
  }
  depthRange(near, far) {
    this._use()
    this._n.glDepthRange(near, far)
  }
  stencilFunc(func, ref, mask) {
    this.stencilFuncSeparate(GL.FRONT_AND_BACK, func, ref, mask)
  }
  stencilFuncSeparate(face, func, ref, mask) {
    this._use()
    this._n.glStencilFuncSeparate(face, func, ref | 0, mask >>> 0)
  }
  stencilMask(mask) {
    this.stencilMaskSeparate(GL.FRONT_AND_BACK, mask)
  }
  stencilMaskSeparate(face, mask) {
    this._use()
    this._n.glStencilMaskSeparate(face, mask >>> 0)
  }
  stencilOp(fail, zfail, zpass) {
    this.stencilOpSeparate(GL.FRONT_AND_BACK, fail, zfail, zpass)
  }
  stencilOpSeparate(face, fail, zfail, zpass) {
    this._use()
    this._n.glStencilOpSeparate(face, fail, zfail, zpass)
  }
  blendColor(r, g, b, a) {
    this._use()
    this._n.glBlendColor(r, g, b, a)
  }
  blendEquation(mode) {
    this.blendEquationSeparate(mode, mode)
  }
  blendEquationSeparate(rgb, alpha) {
    this._use()
    this._n.glBlendEquationSeparate(rgb, alpha)
  }
  blendFunc(src, dst) {
    this.blendFuncSeparate(src, dst, src, dst)
  }
  blendFuncSeparate(srcRgb, dstRgb, srcAlpha, dstAlpha) {
    this._use()
    this._n.glBlendFuncSeparate(srcRgb, dstRgb, srcAlpha, dstAlpha)
  }
  cullFace(mode) {
    this._use()
    this._n.glCullFace(mode)
  }
  frontFace(mode) {
    this._use()
    this._n.glFrontFace(mode)
  }
  lineWidth(w) {
    this._use()
    this._n.glLineWidth(w)
  }
  polygonOffset(factor, units) {
    this._use()
    this._n.glPolygonOffset(factor, units)
  }
  sampleCoverage(value, invert) {
    this._use()
    this._n.glSampleCoverage(value, !!invert)
  }
  hint(target, mode) {
    this._use()
    this._n.glHint(target, mode)
  }
  pixelStorei(pname, value) {
    this._use()
    const v = typeof value === 'boolean' ? (value ? 1 : 0) : value | 0
    if (pname === GL.UNPACK_FLIP_Y_WEBGL) this._flipY = !!v
    if (pname === GL.UNPACK_PREMULTIPLY_ALPHA_WEBGL) this._premultiply = !!v
    this._n.glPixelStorei(pname, v)
  }
  getError() {
    if (this._lost) return GL.CONTEXT_LOST_WEBGL
    this._use()
    return this._n.glGetError()
  }
  flush() {
    this._use()
    this._n.glFlush()
  }
  finish() {
    this._use()
    this._n.glFinish()
  }

  getParameter(pname) {
    this._use()
    switch (pname) {
      case GL.VERSION:
        return 'WebGL 2.0 (Lintel)'
      case GL.SHADING_LANGUAGE_VERSION:
        return 'WebGL GLSL ES 3.00 (Lintel)'
      case GL.VENDOR:
        return 'Lintel'
      case GL.RENDERER:
        return 'Lintel WebGL'
      case 0x9245: // UNMASKED_VENDOR_WEBGL
        return this._n.glGetParameterString(GL.VENDOR)
      case 0x9246: // UNMASKED_RENDERER_WEBGL
        return this._n.glGetParameterString(GL.RENDERER)
      case GL.UNPACK_FLIP_Y_WEBGL:
        return this._flipY
      case GL.UNPACK_PREMULTIPLY_ALPHA_WEBGL:
        return this._premultiply
      case GL.UNPACK_COLORSPACE_CONVERSION_WEBGL:
        return GL.BROWSER_DEFAULT_WEBGL
      case GL.COLOR_WRITEMASK:
        return this._n.glGetParameterI(pname, 4).map(Boolean)
      case GL.COMPRESSED_TEXTURE_FORMATS:
        return new Uint32Array(0)
      default:
    }
    if (STRING_PARAMS.has(pname)) return this._n.glGetParameterString(pname)
    if (BOOL_PARAMS.has(pname)) return !!this._n.glGetParameterI(pname, 1)[0]
    if (FLOAT_PARAMS.has(pname)) return this._n.glGetParameterF(pname, 1)[0]
    if (FLOAT_ARRAY_PARAMS[pname]) {
      return new Float32Array(this._n.glGetParameterF(pname, FLOAT_ARRAY_PARAMS[pname]))
    }
    if (INT_ARRAY_PARAMS[pname]) {
      return new Int32Array(this._n.glGetParameterI(pname, INT_ARRAY_PARAMS[pname]))
    }
    const kind = OBJECT_PARAMS[pname]
    if (kind) {
      const n = this._n.glGetParameterI(pname, 1)[0]
      if (kind === 'framebuffer' && n === this._defaultFramebuffer) return null
      return this._objects[kind].get(n) ?? null
    }
    return this._n.glGetParameterI(pname, 1)[0]
  }

  getIndexedParameter(pname, index) {
    this._use()
    const n = this._n.glGetParameterIndexedI(pname, index)
    if (pname === GL.TRANSFORM_FEEDBACK_BUFFER_BINDING || pname === GL.UNIFORM_BUFFER_BINDING) {
      return this._objects.buffer.get(n) ?? null
    }
    return n
  }

  getBufferParameter(target, pname) {
    this._use()
    return this._n.glGetBufferParameter(target, pname)
  }
  getTexParameter(target, pname) {
    this._use()
    const v = this._n.glGetTexParameter(target, pname)
    return pname === GL.TEXTURE_IMMUTABLE_FORMAT ? !!v : v
  }
  getRenderbufferParameter(target, pname) {
    this._use()
    return this._n.glGetRenderbufferParameter(target, pname)
  }
  getFramebufferAttachmentParameter(target, attachment, pname) {
    this._use()
    const v = this._n.glGetFramebufferAttachmentParameter(target, attachment, pname)
    if (pname === GL.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME) {
      const type = this._n.glGetFramebufferAttachmentParameter(
        target,
        attachment,
        GL.FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE,
      )
      if (type === GL.TEXTURE) return this._objects.texture.get(v) ?? null
      if (type === GL.RENDERBUFFER) return this._objects.renderbuffer.get(v) ?? null
      return null
    }
    return v
  }
  getInternalformatParameter(target, format, pname) {
    this._use()
    if (pname === GL.SAMPLES) {
      const n = this._n.glGetInternalformatParameter(target, format, GL.NUM_SAMPLE_COUNTS, 1)[0]
      return new Int32Array(n ? this._n.glGetInternalformatParameter(target, format, pname, n) : [])
    }
    return null
  }
  getVertexAttrib(index, pname) {
    this._use()
    const v = this._n.glGetVertexAttrib(index, pname)
    if (pname === GL.CURRENT_VERTEX_ATTRIB) return new Float32Array(v)
    if (pname === GL.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) {
      return this._objects.buffer.get(v[0]) ?? null
    }
    if (
      pname === GL.VERTEX_ATTRIB_ARRAY_ENABLED ||
      pname === GL.VERTEX_ATTRIB_ARRAY_NORMALIZED ||
      pname === GL.VERTEX_ATTRIB_ARRAY_INTEGER
    ) {
      return !!v[0]
    }
    return v[0]
  }
  getSamplerParameter(sampler, pname) {
    this._use()
    return this._n.glGetSamplerParameter(id(sampler), pname)
  }
  getQueryParameter(query, pname) {
    this._use()
    const v = this._n.glGetQueryParameter(id(query), pname)
    return pname === GL.QUERY_RESULT_AVAILABLE ? !!v : v
  }
  getQuery(target, pname) {
    return null
  }

  // --- extensions --------------------------------------------------------------------------

  _hasGl(...names) {
    return names.some((n) => this._glExtensions.has(n))
  }

  _extension(name) {
    const desktop = !this._gles
    switch (name) {
      case 'EXT_color_buffer_float':
        return desktop || this._hasGl('GL_EXT_color_buffer_float') ? {} : null
      case 'EXT_color_buffer_half_float':
        return desktop || this._hasGl('GL_EXT_color_buffer_half_float', 'GL_EXT_color_buffer_float')
          ? { RGBA16F_EXT: 0x881a, RGB16F_EXT: 0x881b }
          : null
      case 'OES_texture_float_linear':
        return desktop || this._hasGl('GL_OES_texture_float_linear') ? {} : null
      case 'EXT_float_blend':
        return desktop || this._hasGl('GL_EXT_float_blend') ? {} : null
      case 'EXT_texture_filter_anisotropic':
        return this._hasGl('GL_EXT_texture_filter_anisotropic', 'GL_ARB_texture_filter_anisotropic')
          ? { TEXTURE_MAX_ANISOTROPY_EXT: 0x84fe, MAX_TEXTURE_MAX_ANISOTROPY_EXT: 0x84ff }
          : null
      case 'WEBGL_compressed_texture_s3tc':
        return this._hasGl('GL_EXT_texture_compression_s3tc')
          ? {
              COMPRESSED_RGB_S3TC_DXT1_EXT: 0x83f0,
              COMPRESSED_RGBA_S3TC_DXT1_EXT: 0x83f1,
              COMPRESSED_RGBA_S3TC_DXT3_EXT: 0x83f2,
              COMPRESSED_RGBA_S3TC_DXT5_EXT: 0x83f3,
            }
          : null
      case 'EXT_texture_compression_bptc':
        return this._hasGl('GL_ARB_texture_compression_bptc', 'GL_EXT_texture_compression_bptc')
          ? {
              COMPRESSED_RGBA_BPTC_UNORM_EXT: 0x8e8c,
              COMPRESSED_SRGB_ALPHA_BPTC_UNORM_EXT: 0x8e8d,
              COMPRESSED_RGB_BPTC_SIGNED_FLOAT_EXT: 0x8e8e,
              COMPRESSED_RGB_BPTC_UNSIGNED_FLOAT_EXT: 0x8e8f,
            }
          : null
      case 'WEBGL_debug_renderer_info':
        return { UNMASKED_VENDOR_WEBGL: 0x9245, UNMASKED_RENDERER_WEBGL: 0x9246 }
      case 'WEBGL_lose_context':
        return { loseContext: () => {}, restoreContext: () => {} }
      default:
        return null
    }
  }

  getExtension(name) {
    if (!(name in this._extensions)) {
      this._use()
      this._extensions[name] = this._extension(name)
    }
    return this._extensions[name]
  }

  getSupportedExtensions() {
    return [
      'EXT_color_buffer_float',
      'EXT_color_buffer_half_float',
      'OES_texture_float_linear',
      'EXT_float_blend',
      'EXT_texture_filter_anisotropic',
      'WEBGL_compressed_texture_s3tc',
      'EXT_texture_compression_bptc',
      'WEBGL_debug_renderer_info',
      'WEBGL_lose_context',
    ].filter((n) => this.getExtension(n))
  }

  // --- buffers -----------------------------------------------------------------------------

  bufferData(target, data, usage, srcOffset, length) {
    this._use()
    if (typeof data === 'number') this._n.glBufferDataSize(target, data, usage)
    else if (data == null) this._n.glBufferDataSize(target, 0, usage)
    else {
      const view = ArrayBuffer.isView(data) ? slice(data, srcOffset, length) : new Uint8Array(data)
      this._n.glBufferData(target, bytesOf(view), usage)
    }
  }
  bufferSubData(target, dstOffset, data, srcOffset, length) {
    this._use()
    const view = ArrayBuffer.isView(data) ? slice(data, srcOffset, length) : new Uint8Array(data)
    this._n.glBufferSubData(target, dstOffset, bytesOf(view))
  }
  copyBufferSubData(read, write, readOffset, writeOffset, size) {
    this._use()
    this._n.glCopyBufferSubData(read, write, readOffset, writeOffset, size)
  }
  getBufferSubData(target, srcByteOffset, dst, dstOffset, length) {
    this._use()
    this._n.glGetBufferSubData(target, srcByteOffset, bytesOf(slice(dst, dstOffset, length)))
  }

  // --- vertex attributes and drawing -------------------------------------------------------

  enableVertexAttribArray(index) {
    this._use()
    this._n.glEnableVertexAttribArray(index)
  }
  disableVertexAttribArray(index) {
    this._use()
    this._n.glDisableVertexAttribArray(index)
  }
  vertexAttribPointer(index, size, type, normalized, stride, offset) {
    this._use()
    this._n.glVertexAttribPointer(index, size, type, !!normalized, stride, offset)
  }
  vertexAttribIPointer(index, size, type, stride, offset) {
    this._use()
    this._n.glVertexAttribIPointer(index, size, type, stride, offset)
  }
  vertexAttribDivisor(index, divisor) {
    this._use()
    this._n.glVertexAttribDivisor(index, divisor)
  }
  vertexAttrib1f(i, x) {
    this.vertexAttrib4f(i, x, 0, 0, 1)
  }
  vertexAttrib2f(i, x, y) {
    this.vertexAttrib4f(i, x, y, 0, 1)
  }
  vertexAttrib3f(i, x, y, z) {
    this.vertexAttrib4f(i, x, y, z, 1)
  }
  vertexAttrib4f(i, x, y, z, w) {
    this._use()
    this._n.glVertexAttrib4f(i, x, y, z, w)
  }
  vertexAttrib1fv(i, v) {
    this.vertexAttrib4f(i, v[0], 0, 0, 1)
  }
  vertexAttrib2fv(i, v) {
    this.vertexAttrib4f(i, v[0], v[1], 0, 1)
  }
  vertexAttrib3fv(i, v) {
    this.vertexAttrib4f(i, v[0], v[1], v[2], 1)
  }
  vertexAttrib4fv(i, v) {
    this.vertexAttrib4f(i, v[0], v[1], v[2], v[3])
  }
  vertexAttribI4i(i, x, y, z, w) {
    this._use()
    this._n.glVertexAttribI4I(i, x, y, z, w)
  }
  vertexAttribI4ui(i, x, y, z, w) {
    this._use()
    this._n.glVertexAttribI4Ui(i, x, y, z, w)
  }
  vertexAttribI4iv(i, v) {
    this.vertexAttribI4i(i, v[0], v[1], v[2], v[3])
  }
  vertexAttribI4uiv(i, v) {
    this.vertexAttribI4ui(i, v[0], v[1], v[2], v[3])
  }
  drawArrays(mode, first, count) {
    this._use()
    this._n.glDrawArrays(mode, first, count)
  }
  drawElements(mode, count, type, offset) {
    this._use()
    this._n.glDrawElements(mode, count, type, offset)
  }
  drawArraysInstanced(mode, first, count, instances) {
    this._use()
    this._n.glDrawArraysInstanced(mode, first, count, instances)
  }
  drawElementsInstanced(mode, count, type, offset, instances) {
    this._use()
    this._n.glDrawElementsInstanced(mode, count, type, offset, instances)
  }
  drawRangeElements(mode, start, end, count, type, offset) {
    this._use()
    this._n.glDrawRangeElements(mode, start, end, count, type, offset)
  }
  drawBuffers(buffers) {
    this._use()
    this._n.glDrawBuffers(Array.from(buffers))
  }
  readBuffer(src) {
    this._use()
    this._n.glReadBuffer(src)
  }
  clearBufferfv(buffer, drawBuffer, values, srcOffset) {
    this._use()
    this._n.glClearBufferFv(buffer, drawBuffer, asFloat32(values, srcOffset))
  }
  clearBufferiv(buffer, drawBuffer, values, srcOffset) {
    this._use()
    this._n.glClearBufferIv(buffer, drawBuffer, asInt32(values, srcOffset))
  }
  clearBufferuiv(buffer, drawBuffer, values, srcOffset) {
    this._use()
    this._n.glClearBufferUiv(buffer, drawBuffer, asUint32(values, srcOffset))
  }
  clearBufferfi(buffer, drawBuffer, depth, stencil) {
    this._use()
    this._n.glClearBufferFi(buffer, drawBuffer, depth, stencil)
  }

  // --- shaders and programs ----------------------------------------------------------------

  shaderSource(shader, source) {
    this._use()
    shader._source = source
    this._n.glShaderSource(shader._id, this._gles ? source : toDesktopGlsl(source, shader._type))
  }
  getShaderSource(shader) {
    return shader?._source ?? null
  }
  compileShader(shader) {
    this._use()
    this._n.glCompileShader(shader._id)
  }
  getShaderParameter(shader, pname) {
    this._use()
    if (pname === GL.SHADER_TYPE) return shader._type
    if (pname === GL.DELETE_STATUS) return shader._deleted
    return !!this._n.glGetShaderParameter(shader._id, pname)
  }
  getShaderInfoLog(shader) {
    this._use()
    return this._n.glGetShaderInfoLog(shader._id)
  }
  getShaderPrecisionFormat(shaderType, precisionType) {
    this._use()
    return new WebGLShaderPrecisionFormat(
      this._n.glGetShaderPrecisionFormat(shaderType, precisionType),
    )
  }
  attachShader(program, shader) {
    this._use()
    this._n.glAttachShader(program._id, shader._id)
  }
  detachShader(program, shader) {
    this._use()
    this._n.glDetachShader(program._id, shader._id)
  }
  linkProgram(program) {
    this._use()
    this._n.glLinkProgram(program._id)
  }
  validateProgram(program) {
    this._use()
    this._n.glValidateProgram(program._id)
  }
  getProgramParameter(program, pname) {
    this._use()
    if (pname === GL.DELETE_STATUS) return program._deleted
    const v = this._n.glGetProgramParameter(program._id, pname)
    return pname === GL.LINK_STATUS || pname === GL.VALIDATE_STATUS ? !!v : v
  }
  getProgramInfoLog(program) {
    this._use()
    return this._n.glGetProgramInfoLog(program._id)
  }
  getAttachedShaders() {
    return []
  }
  bindAttribLocation(program, index, name) {
    this._use()
    this._n.glBindAttribLocation(program._id, index, name)
  }
  getAttribLocation(program, name) {
    this._use()
    return this._n.glGetAttribLocation(program._id, name)
  }
  getFragDataLocation(program, name) {
    this._use()
    return this._n.glGetFragDataLocation(program._id, name)
  }
  getUniformLocation(program, name) {
    this._use()
    const l = this._n.glGetUniformLocation(program._id, name)
    return l < 0 ? null : new WebGLUniformLocation(program, l)
  }
  getActiveUniform(program, index) {
    this._use()
    const info = this._n.glGetActiveUniform(program._id, index)
    return info ? new WebGLActiveInfo(info) : null
  }
  getActiveAttrib(program, index) {
    this._use()
    const info = this._n.glGetActiveAttrib(program._id, index)
    return info ? new WebGLActiveInfo(info) : null
  }
  getUniform(program, location) {
    this._use()
    const info = this._uniformInfo(program, location)
    const [kind, n] = UNIFORM_SHAPE[info?.type] ?? [1, 1]
    const v = this._n.glGetUniform(program._id, location._location, kind, n)
    if (info?.type >= GL.BOOL && info?.type <= GL.BOOL_VEC4) {
      return n === 1 ? !!v[0] : v.map(Boolean)
    }
    if (n === 1) return v[0]
    return kind === 1 ? new Float32Array(v) : kind === 2 ? new Int32Array(v) : new Uint32Array(v)
  }
  _uniformInfo(program, location) {
    const count = this._n.glGetProgramParameter(program._id, GL.ACTIVE_UNIFORMS)
    for (let i = 0; i < count; i++) {
      const info = this._n.glGetActiveUniform(program._id, i)
      const base = info.name.replace(/\[0\]$/, '')
      if (this._n.glGetUniformLocation(program._id, base) === location._location) return info
    }
    return null
  }
  getUniformBlockIndex(program, name) {
    this._use()
    return this._n.glGetUniformBlockIndex(program._id, name)
  }
  uniformBlockBinding(program, index, binding) {
    this._use()
    this._n.glUniformBlockBinding(program._id, index, binding)
  }
  getActiveUniformBlockParameter(program, index, pname) {
    this._use()
    if (pname === GL.UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES) {
      const n = this._n.glGetActiveUniformBlockParameter(
        program._id,
        index,
        GL.UNIFORM_BLOCK_ACTIVE_UNIFORMS,
        1,
      )[0]
      return new Uint32Array(this._n.glGetActiveUniformBlockParameter(program._id, index, pname, n))
    }
    const v = this._n.glGetActiveUniformBlockParameter(program._id, index, pname, 1)[0]
    if (
      pname === GL.UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER ||
      pname === GL.UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER
    ) {
      return !!v
    }
    return v
  }
  getActiveUniformBlockName(program, index) {
    this._use()
    return this._n.glGetActiveUniformBlockName(program._id, index)
  }
  getUniformIndices(program, names) {
    this._use()
    return this._n.glGetUniformIndices(program._id, Array.from(names))
  }
  getActiveUniforms(program, indices, pname) {
    this._use()
    const v = this._n.glGetActiveUniforms(program._id, Array.from(indices), pname)
    return pname === GL.UNIFORM_IS_ROW_MAJOR ? v.map(Boolean) : v
  }
  transformFeedbackVaryings(program, varyings, mode) {
    this._use()
    this._n.glTransformFeedbackVaryings(program._id, Array.from(varyings), mode)
  }
  beginTransformFeedback(mode) {
    this._use()
    this._n.glBeginTransformFeedback(mode)
  }
  endTransformFeedback() {
    this._use()
    this._n.glEndTransformFeedback()
  }

  // --- uniforms ----------------------------------------------------------------------------

  uniform1f(l, x) {
    this._use()
    this._n.glUniformf(l ? l._location : -1, 1, x, 0, 0, 0)
  }
  uniform2f(l, x, y) {
    this._use()
    this._n.glUniformf(l ? l._location : -1, 2, x, y, 0, 0)
  }
  uniform3f(l, x, y, z) {
    this._use()
    this._n.glUniformf(l ? l._location : -1, 3, x, y, z, 0)
  }
  uniform4f(l, x, y, z, w) {
    this._use()
    this._n.glUniformf(l ? l._location : -1, 4, x, y, z, w)
  }
  uniform1i(l, x) {
    this._use()
    this._n.glUniformi(l ? l._location : -1, 1, x | 0, 0, 0, 0)
  }
  uniform2i(l, x, y) {
    this._use()
    this._n.glUniformi(l ? l._location : -1, 2, x | 0, y | 0, 0, 0)
  }
  uniform3i(l, x, y, z) {
    this._use()
    this._n.glUniformi(l ? l._location : -1, 3, x | 0, y | 0, z | 0, 0)
  }
  uniform4i(l, x, y, z, w) {
    this._use()
    this._n.glUniformi(l ? l._location : -1, 4, x | 0, y | 0, z | 0, w | 0)
  }
  uniform1ui(l, x) {
    this._use()
    this._n.glUniformui(l ? l._location : -1, 1, x >>> 0, 0, 0, 0)
  }
  uniform2ui(l, x, y) {
    this._use()
    this._n.glUniformui(l ? l._location : -1, 2, x >>> 0, y >>> 0, 0, 0)
  }
  uniform3ui(l, x, y, z) {
    this._use()
    this._n.glUniformui(l ? l._location : -1, 3, x >>> 0, y >>> 0, z >>> 0, 0)
  }
  uniform4ui(l, x, y, z, w) {
    this._use()
    this._n.glUniformui(l ? l._location : -1, 4, x >>> 0, y >>> 0, z >>> 0, w >>> 0)
  }
  _uniformfv(n, l, v, offset, length) {
    this._use()
    this._n.glUniformfv(l ? l._location : -1, n, asFloat32(v, offset, length))
  }
  _uniformiv(n, l, v, offset, length) {
    this._use()
    this._n.glUniformiv(l ? l._location : -1, n, asInt32(v, offset, length))
  }
  _uniformuiv(n, l, v, offset, length) {
    this._use()
    this._n.glUniformuiv(l ? l._location : -1, n, asUint32(v, offset, length))
  }
  uniform1fv(l, v, o, n) {
    this._uniformfv(1, l, v, o, n)
  }
  uniform2fv(l, v, o, n) {
    this._uniformfv(2, l, v, o, n)
  }
  uniform3fv(l, v, o, n) {
    this._uniformfv(3, l, v, o, n)
  }
  uniform4fv(l, v, o, n) {
    this._uniformfv(4, l, v, o, n)
  }
  uniform1iv(l, v, o, n) {
    this._uniformiv(1, l, v, o, n)
  }
  uniform2iv(l, v, o, n) {
    this._uniformiv(2, l, v, o, n)
  }
  uniform3iv(l, v, o, n) {
    this._uniformiv(3, l, v, o, n)
  }
  uniform4iv(l, v, o, n) {
    this._uniformiv(4, l, v, o, n)
  }
  uniform1uiv(l, v, o, n) {
    this._uniformuiv(1, l, v, o, n)
  }
  uniform2uiv(l, v, o, n) {
    this._uniformuiv(2, l, v, o, n)
  }
  uniform3uiv(l, v, o, n) {
    this._uniformuiv(3, l, v, o, n)
  }
  uniform4uiv(l, v, o, n) {
    this._uniformuiv(4, l, v, o, n)
  }
  _matrix(cols, rows, l, transpose, v, offset, length) {
    this._use()
    this._n.glUniformMatrixfv(
      l ? l._location : -1,
      cols,
      rows,
      !!transpose,
      asFloat32(v, offset, length),
    )
  }
  uniformMatrix2fv(l, t, v, o, n) {
    this._matrix(2, 2, l, t, v, o, n)
  }
  uniformMatrix3fv(l, t, v, o, n) {
    this._matrix(3, 3, l, t, v, o, n)
  }
  uniformMatrix4fv(l, t, v, o, n) {
    this._matrix(4, 4, l, t, v, o, n)
  }
  uniformMatrix2x3fv(l, t, v, o, n) {
    this._matrix(2, 3, l, t, v, o, n)
  }
  uniformMatrix2x4fv(l, t, v, o, n) {
    this._matrix(2, 4, l, t, v, o, n)
  }
  uniformMatrix3x2fv(l, t, v, o, n) {
    this._matrix(3, 2, l, t, v, o, n)
  }
  uniformMatrix3x4fv(l, t, v, o, n) {
    this._matrix(3, 4, l, t, v, o, n)
  }
  uniformMatrix4x2fv(l, t, v, o, n) {
    this._matrix(4, 2, l, t, v, o, n)
  }
  uniformMatrix4x3fv(l, t, v, o, n) {
    this._matrix(4, 3, l, t, v, o, n)
  }

  // --- textures ----------------------------------------------------------------------------

  texParameteri(target, pname, value) {
    this._use()
    this._n.glTexParameteri(target, pname, value | 0)
  }
  texParameterf(target, pname, value) {
    this._use()
    this._n.glTexParameterf(target, pname, value)
  }
  samplerParameteri(sampler, pname, value) {
    this._use()
    this._n.glSamplerParameteri(id(sampler), pname, value | 0)
  }
  samplerParameterf(sampler, pname, value) {
    this._use()
    this._n.glSamplerParameterf(id(sampler), pname, value)
  }
  generateMipmap(target) {
    this._use()
    this._n.glGenerateMipmap(target)
  }
  texStorage2D(target, levels, format, w, h) {
    this._use()
    this._n.glTexStorage2D(target, levels, format, w, h)
  }
  texStorage3D(target, levels, format, w, h, d) {
    this._use()
    this._n.glTexStorage3D(target, levels, format, w, h, d)
  }

  // texImage2D(target, level, internalformat, format, type, source)
  // texImage2D(target, level, internalformat, width, height, border, format, type,
  //            pixels | pboOffset | source [, srcOffset])
  texImage2D(target, level, internal, a, b, c, format, type, data, srcOffset) {
    this._use()
    if (arguments.length === 6) {
      const px = sourcePixels(c, a)
      this._n.glTexImage2D(target, level, internal, px.w, px.h, a, b, px.data, null, px.image)
      return
    }
    if (typeof data === 'number') {
      this._n.glTexImage2D(target, level, internal, a, b, format, type, null, data, false)
    } else if (isSource(data)) {
      const px = sourcePixels(data, format)
      this._n.glTexImage2D(target, level, internal, a, b, format, type, px.data, null, px.image)
    } else {
      const bytes = data ? bytesOf(slice(data, srcOffset)) : null
      this._n.glTexImage2D(target, level, internal, a, b, format, type, bytes, null, false)
    }
  }

  // texSubImage2D(target, level, x, y, format, type, source)
  // texSubImage2D(target, level, x, y, width, height, format, type,
  //               pixels | pboOffset | source [, srcOffset])
  texSubImage2D(target, level, x, y, a, b, c, type, data, srcOffset) {
    this._use()
    if (arguments.length === 7) {
      const px = sourcePixels(c, a)
      this._n.glTexSubImage2D(target, level, x, y, px.w, px.h, a, b, px.data, null, px.image)
      return
    }
    if (typeof data === 'number') {
      this._n.glTexSubImage2D(target, level, x, y, a, b, c, type, null, data, false)
    } else if (isSource(data)) {
      const px = sourcePixels(data, c)
      this._n.glTexSubImage2D(target, level, x, y, a, b, c, type, px.data, null, px.image)
    } else if (data) {
      this._n.glTexSubImage2D(
        target,
        level,
        x,
        y,
        a,
        b,
        c,
        type,
        bytesOf(slice(data, srcOffset)),
        null,
        false,
      )
    }
  }

  texImage3D(target, level, internal, w, h, d, border, format, type, data, srcOffset) {
    this._use()
    if (typeof data === 'number') {
      this._n.glTexImage3D(target, level, internal, w, h, d, format, type, null, data)
    } else if (isSource(data)) {
      this._n.glTexImage3D(
        target,
        level,
        internal,
        w,
        h,
        d,
        format,
        type,
        sourcePixels(data, format).data,
        null,
      )
    } else {
      const bytes = data ? bytesOf(slice(data, srcOffset)) : null
      this._n.glTexImage3D(target, level, internal, w, h, d, format, type, bytes, null)
    }
  }

  texSubImage3D(target, level, x, y, z, w, h, d, format, type, data, srcOffset) {
    this._use()
    if (typeof data === 'number') {
      this._n.glTexSubImage3D(target, level, x, y, z, w, h, d, format, type, null, data, false)
    } else if (isSource(data)) {
      const px = sourcePixels(data, format)
      this._n.glTexSubImage3D(
        target,
        level,
        x,
        y,
        z,
        w,
        h,
        d,
        format,
        type,
        px.data,
        null,
        px.image,
      )
    } else if (data) {
      const bytes = bytesOf(slice(data, srcOffset))
      this._n.glTexSubImage3D(target, level, x, y, z, w, h, d, format, type, bytes, null, false)
    }
  }

  compressedTexImage2D(target, level, internal, w, h, border, data, srcOffset, length) {
    this._use()
    this._n.glCompressedTexImage2D(
      target,
      level,
      internal,
      w,
      h,
      bytesOf(slice(data, srcOffset, length)),
    )
  }
  compressedTexSubImage2D(target, level, x, y, w, h, format, data, srcOffset, length) {
    this._use()
    this._n.glCompressedTexSubImage2D(
      target,
      level,
      x,
      y,
      w,
      h,
      format,
      bytesOf(slice(data, srcOffset, length)),
    )
  }
  compressedTexImage3D(target, level, internal, w, h, d, border, data, srcOffset, length) {
    this._use()
    this._n.glCompressedTexImage3D(
      target,
      level,
      internal,
      w,
      h,
      d,
      bytesOf(slice(data, srcOffset, length)),
    )
  }
  compressedTexSubImage3D(target, level, x, y, z, w, h, d, format, data, srcOffset, length) {
    this._use()
    this._n.glCompressedTexSubImage3D(
      target,
      level,
      x,
      y,
      z,
      w,
      h,
      d,
      format,
      bytesOf(slice(data, srcOffset, length)),
    )
  }
  copyTexImage2D(target, level, internal, x, y, w, h) {
    this._use()
    this._n.glCopyTexImage2D(target, level, internal, x, y, w, h)
  }
  copyTexSubImage2D(target, level, xoff, yoff, x, y, w, h) {
    this._use()
    this._n.glCopyTexSubImage2D(target, level, xoff, yoff, x, y, w, h)
  }
  copyTexSubImage3D(target, level, xoff, yoff, zoff, x, y, w, h) {
    this._use()
    this._n.glCopyTexSubImage3D(target, level, xoff, yoff, zoff, x, y, w, h)
  }

  // --- renderbuffers and framebuffers ------------------------------------------------------

  renderbufferStorage(target, format, w, h) {
    this._use()
    this._n.glRenderbufferStorage(target, format, w, h)
  }
  renderbufferStorageMultisample(target, samples, format, w, h) {
    this._use()
    this._n.glRenderbufferStorageMultisample(target, samples, format, w, h)
  }
  framebufferTexture2D(target, attachment, textarget, texture, level) {
    this._use()
    this._n.glFramebufferTexture2D(target, attachment, textarget, id(texture), level)
  }
  framebufferTextureLayer(target, attachment, texture, level, layer) {
    this._use()
    this._n.glFramebufferTextureLayer(target, attachment, id(texture), level, layer)
  }
  framebufferRenderbuffer(target, attachment, rbtarget, renderbuffer) {
    this._use()
    this._n.glFramebufferRenderbuffer(target, attachment, rbtarget, id(renderbuffer))
  }
  checkFramebufferStatus(target) {
    this._use()
    return this._n.glCheckFramebufferStatus(target)
  }
  blitFramebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter) {
    this._use()
    this._n.glBlitFramebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter)
  }
  invalidateFramebuffer(target, attachments) {
    this._use()
    this._n.glInvalidateFramebuffer(target, Array.from(attachments))
  }
  invalidateSubFramebuffer(target, attachments) {
    this.invalidateFramebuffer(target, attachments)
  }
  readPixels(x, y, w, h, format, type, dst, dstOffset) {
    this._use()
    if (typeof dst === 'number') this._n.glReadPixels(x, y, w, h, format, type, null, dst)
    else if (dst)
      this._n.glReadPixels(x, y, w, h, format, type, bytesOf(slice(dst, dstOffset)), null)
  }

  // --- queries and syncs -------------------------------------------------------------------

  beginQuery(target, query) {
    this._use()
    this._n.glBeginQuery(target, id(query))
  }
  endQuery(target) {
    this._use()
    this._n.glEndQuery(target)
  }
  fenceSync(condition, flags) {
    this._use()
    const n = this._n.glFenceSync(condition, flags)
    return n ? new WebGLSync(n) : null
  }
  clientWaitSync(sync, flags, timeout) {
    this._use()
    return this._n.glClientWaitSync(id(sync), flags, timeout)
  }
  waitSync(sync) {
    this._use()
    this._n.glWaitSync(id(sync))
  }
  getSyncParameter(sync, pname) {
    this._use()
    return this._n.glGetSyncParameter(id(sync), pname)
  }
  deleteSync(sync) {
    if (!sync || sync._deleted) return
    this._use()
    this._n.glDeleteSync(sync._id)
    sync._deleted = true
  }
  isSync(sync) {
    return !!sync && !sync._deleted
  }
}

// Queries of a destroyed context give null, as WebGL's do on a lost context.
const KEEP_WHEN_LOST = new Set([
  'getContextAttributes',
  'getError',
  'getExtension',
  'getSupportedExtensions',
  'getShaderSource',
])
for (const name of Object.getOwnPropertyNames(WebGL2RenderingContext.prototype)) {
  if (!/^get[A-Z]/.test(name) || KEEP_WHEN_LOST.has(name)) continue
  const query = WebGL2RenderingContext.prototype[name]
  WebGL2RenderingContext.prototype[name] = function (...args) {
    return this._lost ? null : query.apply(this, args)
  }
}

Object.assign(WebGL2RenderingContext.prototype, GL)
Object.assign(WebGL2RenderingContext, GL)
WebGL2RenderingContext.prototype.TIMEOUT_IGNORED = -1
WebGL2RenderingContext.TIMEOUT_IGNORED = -1

// WebGL shaders are GLSL ES. A desktop GL context (the render thread's API decides which) takes
// GLSL 3.30 with the same meaning for what WebGL 2 allows; ES precision statements are allowed
// there and ignored. GLSL ES 1.00 (no #version, or #version 100: three's RawShaderMaterial
// passes) becomes 3.30 too, with its old names mapped to the new ones, as ANGLE does.
const ES1_COMMON = ['#define texture2D texture', '#define textureCube texture']
const ES1_VERTEX = ['#define attribute in', '#define varying out', ...ES1_COMMON]
const ES1_FRAGMENT = [
  '#define varying in',
  ...ES1_COMMON,
  '#define texture2DLodEXT textureLod',
  '#define textureCubeLodEXT textureLod',
  '#define texture2DGradEXT textureGrad',
  'out vec4 lintel_FragColor;',
  '#define gl_FragColor lintel_FragColor',
  '#define gl_FragDepthEXT gl_FragDepth',
]
const ES3_VERSION = /^\s*#version\s+300\s+es\b/
const ES1_VERSION = /^\s*#version\s+100\b[^\n]*/

export const toDesktopGlsl = (source, type = GL.FRAGMENT_SHADER) => {
  if (ES3_VERSION.test(source)) return source.replace(ES3_VERSION, '#version 330 core')
  const body = source.replace(ES1_VERSION, '')
  const prelude = type === GL.VERTEX_SHADER ? ES1_VERTEX : ES1_FRAGMENT
  // ES 1.00 extensions that are core in GLSL 3.30 (derivatives, frag depth, LOD) are dropped:
  // desktop GLSL rejects unknown ones that a shader requires.
  const kept = body.replace(
    /^[ \t]*#extension\s+GL_(OES_standard_derivatives|EXT_frag_depth|EXT_shader_texture_lod|EXT_draw_buffers)\b[^\n]*/gm,
    '',
  )
  return ['#version 330 core', ...prelude, '#line 1', kept].join('\n')
}

// Create a context for a GLView of `width`×`height` pixels; null while there is no GL yet.
export const createContext = (canvas, width, height, attributes = {}) => {
  const attrs = {
    alpha: true,
    antialias: true,
    depth: true,
    stencil: false,
    premultipliedAlpha: true,
    preserveDrawingBuffer: true,
    powerPreference: 'default',
    failIfMajorPerformanceCaveat: false,
    desynchronized: false,
    xrCompatible: false,
    ...attributes,
  }
  const contextId = native.glCreate({
    width: Math.max(1, Math.round(width)),
    height: Math.max(1, Math.round(height)),
    antialias: attrs.antialias,
    alpha: attrs.alpha,
    depth: attrs.depth,
    stencil: attrs.stencil,
  })
  if (!contextId) return null
  current = contextId
  return new WebGL2RenderingContext(contextId, canvas, attrs)
}
