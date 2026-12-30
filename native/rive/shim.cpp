// The Rive C++ runtime behind a C interface for native/src/rive.rs (docs §11.7).
//
// - Drawing: Rive's Factory and Renderer are implemented here as thin objects that call back
//   into Rust (lintel_rive_* functions defined in rive.rs), which draws with skia-safe. Paths
//   keep Rive's RawPath and build the Rust path once per change; gradients and images are
//   Rust objects owned by the C++ object. No Skia C++ is compiled here, so there is no Skia
//   ABI to match.
// - Playback: opaque handles for a file, an artboard instance, linear animation instances and
//   state machine instances. Strings go out through one per-thread buffer, valid until the
//   next call that returns a string.
// - All of it runs on the render thread, except import (a worker thread; it only touches the
//   factory, whose Rust objects are thread-safe).

#include <cstdint>
#include <cstring>
#include <memory>
#include <string>
#include <vector>

#include "rive/animation/animation_state.hpp"
#include "rive/animation/any_state.hpp"
#include "rive/animation/entry_state.hpp"
#include "rive/animation/exit_state.hpp"
#include "rive/animation/linear_animation.hpp"
#include "rive/animation/linear_animation_instance.hpp"
#include "rive/animation/state_machine_input_instance.hpp"
#include "rive/animation/state_machine_instance.hpp"
#include "rive/artboard.hpp"
#include "rive/custom_property_boolean.hpp"
#include "rive/custom_property_number.hpp"
#include "rive/custom_property_string.hpp"
#include "rive/event.hpp"
#include "rive/event_report.hpp"
#include "rive/factory.hpp"
#include "rive/file.hpp"
#include "rive/layout.hpp"
#include "rive/math/raw_path.hpp"
#include "rive/open_url_event.hpp"
#include "rive/renderer.hpp"
#include "rive/text/text_value_run.hpp"

using namespace rive;

extern "C" {
// Defined in Rust (native/src/rive.rs).
void *lintel_rive_path_new(const uint8_t *verbs, size_t verb_count, const float *points,
                           size_t point_count, uint32_t fill_rule);
void lintel_rive_path_free(void *path);
// kind 0: linear (params sx, sy, ex, ey), 1: radial (params cx, cy, radius).
void *lintel_rive_shader_new(uint32_t kind, const float *params, const uint32_t *colors,
                             const float *stops, size_t count);
void lintel_rive_shader_free(void *shader);
void *lintel_rive_image_decode(const uint8_t *bytes, size_t len, int32_t *width, int32_t *height);
void *lintel_rive_image_from_pixels(uint32_t width, uint32_t height, const uint8_t *rgba_premul);
void lintel_rive_image_free(void *image);

// One draw call's paint, flattened.
struct LintelRivePaint {
  uint32_t fill;  // 1 fill, 0 stroke
  uint32_t color; // ARGB
  float thickness;
  uint32_t join; // miter, round, bevel
  uint32_t cap;  // butt, round, square
  uint32_t blend;
  void *shader; // null: solid color
  float shader_transform[6];
  float opacity; // the renderer's modulated opacity, times nothing else
};

// The Rust side of a Renderer: a canvas and these callbacks.
struct LintelRiveCanvas {
  void *ctx;
  void (*save)(void *ctx);
  void (*restore)(void *ctx);
  void (*transform)(void *ctx, const float *m6);
  void (*draw_path)(void *ctx, void *path, const LintelRivePaint *paint);
  void (*clip_path)(void *ctx, void *path);
  void (*draw_image)(void *ctx, void *image, uint32_t blend, float opacity);
  void (*draw_image_mesh)(void *ctx, void *image, const float *vertices, const float *uvs,
                          uint32_t vertex_count, const uint16_t *indices, uint32_t index_count,
                          uint32_t blend, float opacity);
};
}

namespace {

thread_local std::string g_out;

const char *out(std::string s) {
  g_out = std::move(s);
  return g_out.c_str();
}

void mat6(const Mat2D &m, float *o) {
  for (int i = 0; i < 6; i++)
    o[i] = m[i];
}

class LintelPath : public RenderPath {
public:
  LintelPath() = default;
  LintelPath(RawPath &raw, FillRule rule) : m_rule(rule) { m_raw.swap(raw); }
  ~LintelPath() override {
    if (m_handle)
      lintel_rive_path_free(m_handle);
  }
  void rewind() override {
    m_raw.rewind();
    m_dirty = true;
  }
  void fillRule(FillRule value) override {
    m_rule = value;
    m_dirty = true;
  }
  void moveTo(float x, float y) override {
    m_raw.move({x, y});
    m_dirty = true;
  }
  void lineTo(float x, float y) override {
    m_raw.line({x, y});
    m_dirty = true;
  }
  void cubicTo(float ox, float oy, float ix, float iy, float x, float y) override {
    m_raw.cubic({ox, oy}, {ix, iy}, {x, y});
    m_dirty = true;
  }
  void close() override {
    m_raw.close();
    m_dirty = true;
  }
  void addRenderPath(const RenderPath *path, const Mat2D &transform) override {
    m_raw.addPath(static_cast<const LintelPath *>(path)->m_raw, &transform);
    m_dirty = true;
  }
  void addRawPath(const RawPath &path) override {
    m_raw.addPath(path);
    m_dirty = true;
  }

  // The Rust path, rebuilt after a change.
  void *handle() {
    if (m_dirty || !m_handle) {
      if (m_handle)
        lintel_rive_path_free(m_handle);
      auto verbs = m_raw.verbs();
      auto points = m_raw.points();
      m_handle = lintel_rive_path_new(reinterpret_cast<const uint8_t *>(verbs.data()), verbs.size(),
                                      reinterpret_cast<const float *>(points.data()), points.size(),
                                      static_cast<uint32_t>(m_rule));
      m_dirty = false;
    }
    return m_handle;
  }

private:
  RawPath m_raw;
  FillRule m_rule = FillRule::nonZero;
  void *m_handle = nullptr;
  bool m_dirty = true;
};

class LintelShader : public RenderShader {
public:
  explicit LintelShader(void *handle) : m_handle(handle) {}
  ~LintelShader() override {
    if (m_handle)
      lintel_rive_shader_free(m_handle);
  }
  void *handle() const { return m_handle; }

private:
  void *m_handle;
};

class LintelPaint : public RenderPaint {
public:
  void style(RenderPaintStyle value) override { m_fill = value == RenderPaintStyle::fill; }
  void color(ColorInt value) override { m_color = value; }
  void thickness(float value) override { m_thickness = value; }
  void join(StrokeJoin value) override { m_join = static_cast<uint32_t>(value); }
  void cap(StrokeCap value) override { m_cap = static_cast<uint32_t>(value); }
  void blendMode(BlendMode value) override { m_blend = static_cast<uint32_t>(value); }
  void shader(rcp<RenderShader> value) override { m_shader = std::move(value); }
  void shaderTransform(const Mat2D &transform) override { m_shaderTransform = transform; }
  void invalidateStroke() override {}

  LintelRivePaint flat(float opacity) const {
    LintelRivePaint p;
    p.fill = m_fill ? 1 : 0;
    p.color = m_color;
    p.thickness = m_thickness;
    p.join = m_join;
    p.cap = m_cap;
    p.blend = m_blend;
    p.shader = m_shader ? static_cast<LintelShader *>(m_shader.get())->handle() : nullptr;
    mat6(m_shaderTransform, p.shader_transform);
    p.opacity = opacity;
    return p;
  }

private:
  bool m_fill = true;
  ColorInt m_color = 0xff000000;
  float m_thickness = 1;
  uint32_t m_join = 0;
  uint32_t m_cap = 0;
  uint32_t m_blend = static_cast<uint32_t>(BlendMode::srcOver);
  rcp<RenderShader> m_shader;
  Mat2D m_shaderTransform;
};

class LintelImage : public RenderImage {
public:
  LintelImage(void *handle, int width, int height) : m_handle(handle) {
    m_Width = width;
    m_Height = height;
  }
  ~LintelImage() override {
    if (m_handle)
      lintel_rive_image_free(m_handle);
  }
  void *handle() const { return m_handle; }

private:
  void *m_handle;
};

class LintelBuffer : public RenderBuffer {
public:
  LintelBuffer(RenderBufferType type, RenderBufferFlags flags, size_t size)
      : RenderBuffer(type, flags, size), m_bytes(size) {}
  const void *data() const { return m_bytes.data(); }

protected:
  void *onMap() override { return m_bytes.data(); }
  void onUnmap() override {}

private:
  std::vector<uint8_t> m_bytes;
};

class LintelFactory : public Factory {
public:
  rcp<RenderBuffer> makeRenderBuffer(RenderBufferType type, RenderBufferFlags flags,
                                     size_t size) override {
    return make_rcp<LintelBuffer>(type, flags, size);
  }
  rcp<RenderShader> makeLinearGradient(float sx, float sy, float ex, float ey,
                                       const ColorInt colors[], const float stops[],
                                       size_t count) override {
    const float params[4] = {sx, sy, ex, ey};
    return make_rcp<LintelShader>(lintel_rive_shader_new(0, params, colors, stops, count));
  }
  rcp<RenderShader> makeRadialGradient(float cx, float cy, float radius, const ColorInt colors[],
                                       const float stops[], size_t count) override {
    const float params[3] = {cx, cy, radius};
    return make_rcp<LintelShader>(lintel_rive_shader_new(1, params, colors, stops, count));
  }
  rcp<RenderPath> makeRenderPath(RawPath &raw, FillRule rule) override {
    return make_rcp<LintelPath>(raw, rule);
  }
  rcp<RenderPath> makeEmptyRenderPath() override { return make_rcp<LintelPath>(); }
  rcp<RenderPaint> makeRenderPaint() override { return make_rcp<LintelPaint>(); }
  rcp<RenderImage> decodeImage(Span<const uint8_t> bytes) override {
    int32_t w = 0, h = 0;
    void *handle = lintel_rive_image_decode(bytes.data(), bytes.size(), &w, &h);
    return handle ? make_rcp<LintelImage>(handle, w, h) : nullptr;
  }

protected:
  rcp<RenderImage> onMakeImageFromPixels(uint32_t width, uint32_t height,
                                         Span<const uint8_t> rgba) override {
    void *handle = lintel_rive_image_from_pixels(width, height, rgba.data());
    return handle ? make_rcp<LintelImage>(handle, (int)width, (int)height) : nullptr;
  }
};

LintelFactory &factory() {
  static LintelFactory f;
  return f;
}

class LintelRenderer : public Renderer {
public:
  explicit LintelRenderer(const LintelRiveCanvas *c) : m_c(c) {}
  void save() override {
    m_opacities.push_back(m_opacity);
    m_c->save(m_c->ctx);
  }
  void restore() override {
    if (!m_opacities.empty()) {
      m_opacity = m_opacities.back();
      m_opacities.pop_back();
    }
    m_c->restore(m_c->ctx);
  }
  void transform(const Mat2D &m) override {
    float o[6];
    mat6(m, o);
    m_c->transform(m_c->ctx, o);
  }
  void drawPath(RenderPath *path, RenderPaint *paint) override {
    auto p = static_cast<LintelPaint *>(paint)->flat(m_opacity);
    m_c->draw_path(m_c->ctx, static_cast<LintelPath *>(path)->handle(), &p);
  }
  void clipPath(RenderPath *path) override {
    m_c->clip_path(m_c->ctx, static_cast<LintelPath *>(path)->handle());
  }
  void drawImage(const RenderImage *image, ImageSampler, BlendMode blend, float opacity) override {
    if (!image)
      return;
    m_c->draw_image(m_c->ctx, static_cast<const LintelImage *>(image)->handle(),
                    static_cast<uint32_t>(blend), opacity * m_opacity);
  }
  void drawImageMesh(const RenderImage *image, ImageSampler, rcp<RenderBuffer> vertices,
                     rcp<RenderBuffer> uvs, rcp<RenderBuffer> indices, uint32_t vertexCount,
                     uint32_t indexCount, BlendMode blend, float opacity) override {
    if (!image || !vertices || !uvs || !indices)
      return;
    m_c->draw_image_mesh(
        m_c->ctx, static_cast<const LintelImage *>(image)->handle(),
        static_cast<const float *>(static_cast<LintelBuffer *>(vertices.get())->data()),
        static_cast<const float *>(static_cast<LintelBuffer *>(uvs.get())->data()), vertexCount,
        static_cast<const uint16_t *>(static_cast<LintelBuffer *>(indices.get())->data()),
        indexCount, static_cast<uint32_t>(blend), opacity * m_opacity);
  }
  void modulateOpacity(float opacity) override { m_opacity *= opacity; }

private:
  const LintelRiveCanvas *m_c;
  float m_opacity = 1;
  std::vector<float> m_opacities;
};

// JSON string escaping for event payloads.
void json_string(std::string &o, const std::string &s) {
  o += '"';
  for (unsigned char c : s) {
    switch (c) {
    case '"':
      o += "\\\"";
      break;
    case '\\':
      o += "\\\\";
      break;
    case '\n':
      o += "\\n";
      break;
    case '\r':
      o += "\\r";
      break;
    case '\t':
      o += "\\t";
      break;
    default:
      if (c < 0x20) {
        char buf[8];
        snprintf(buf, sizeof buf, "\\u%04x", c);
        o += buf;
      } else {
        o += static_cast<char>(c);
      }
    }
  }
  o += '"';
}

void json_number(std::string &o, double v) {
  char buf[32];
  snprintf(buf, sizeof buf, "%.9g", v);
  o += buf;
}

Mat2D alignment(Artboard *ab, uint32_t fit, float ax, float ay, float w, float h) {
  return computeAlignment(static_cast<Fit>(fit), Alignment(ax, ay), AABB(0, 0, w, h), ab->bounds());
}

} // namespace

struct LintelRiveFile {
  rcp<File> file;
};
struct LintelRiveArtboard {
  std::unique_ptr<ArtboardInstance> artboard;
};

extern "C" {

// --- File ---

// result: 0 success, 1 unsupported version, 2 malformed (rive::ImportResult).
LintelRiveFile *lintel_rive_file_import(const uint8_t *bytes, size_t len, int32_t *result) {
  ImportResult r = ImportResult::malformed;
  auto file = File::import(Span<const uint8_t>(bytes, len), &factory(), &r);
  *result = static_cast<int32_t>(r);
  return file ? new LintelRiveFile{std::move(file)} : nullptr;
}

void lintel_rive_file_free(LintelRiveFile *f) { delete f; }

// --- Artboard ---

// The named artboard, or the default one when name is null. Null when there is none.
LintelRiveArtboard *lintel_rive_artboard_new(LintelRiveFile *f, const char *name) {
  auto ab = name ? f->file->artboardNamed(name) : f->file->artboardDefault();
  return ab ? new LintelRiveArtboard{std::move(ab)} : nullptr;
}

void lintel_rive_artboard_free(LintelRiveArtboard *a) { delete a; }

size_t lintel_rive_artboard_animation_count(LintelRiveArtboard *a) {
  return a->artboard->animationCount();
}
const char *lintel_rive_artboard_animation_name(LintelRiveArtboard *a, size_t i) {
  return out(a->artboard->animationNameAt(i));
}
size_t lintel_rive_artboard_state_machine_count(LintelRiveArtboard *a) {
  return a->artboard->stateMachineCount();
}
const char *lintel_rive_artboard_state_machine_name(LintelRiveArtboard *a, size_t i) {
  return out(a->artboard->stateMachineNameAt(i));
}

// Fit::layout: the artboard takes the view size.
void lintel_rive_artboard_set_size(LintelRiveArtboard *a, float w, float h) {
  a->artboard->width(w);
  a->artboard->height(h);
}

bool lintel_rive_artboard_advance(LintelRiveArtboard *a, float secs) {
  return a->artboard->advance(secs);
}

void lintel_rive_artboard_draw(LintelRiveArtboard *a, const LintelRiveCanvas *canvas, uint32_t fit,
                               float ax, float ay, float w, float h) {
  LintelRenderer r(canvas);
  r.save();
  r.transform(alignment(a->artboard.get(), fit, ax, ay, w, h));
  a->artboard->draw(&r);
  r.restore();
}

// View point to artboard point. False when the transform does not invert.
bool lintel_rive_artboard_to_local(LintelRiveArtboard *a, uint32_t fit, float ax, float ay, float w,
                                   float h, float *x, float *y) {
  Mat2D inverse;
  if (!alignment(a->artboard.get(), fit, ax, ay, w, h).invert(&inverse))
    return false;
  Vec2D p = inverse * Vec2D(*x, *y);
  *x = p.x;
  *y = p.y;
  return true;
}

// False when the artboard has no text run with that name.
bool lintel_rive_artboard_set_text_run(LintelRiveArtboard *a, const char *name, const char *text) {
  auto run = a->artboard->find<TextValueRun>(name);
  if (!run)
    return false;
  run->text(text);
  return true;
}

// --- Linear animation ---

LinearAnimationInstance *lintel_rive_animation_new(LintelRiveArtboard *a, const char *name) {
  return a->artboard->animationNamed(name).release();
}

void lintel_rive_animation_free(LinearAnimationInstance *anim) { delete anim; }

// Advance and apply. Returns true while it keeps going (a one-shot stops at its end; not
// advance()'s result, which is false for a zero step); sets *looped when it wrapped (loop or
// ping-pong) or a one-shot reached its end.
bool lintel_rive_animation_advance(LinearAnimationInstance *anim, float secs, bool *looped) {
  anim->advance(secs);
  anim->apply();
  *looped = anim->didLoop();
  return anim->keepGoing();
}

// rive::Loop: 0 one-shot, 1 loop, 2 ping-pong.
int32_t lintel_rive_animation_loop(LinearAnimationInstance *anim) { return anim->loopValue(); }
void lintel_rive_animation_set_loop(LinearAnimationInstance *anim, int32_t loop) {
  anim->loopValue(loop);
}
// Direction: 1 forwards, -1 backwards.
void lintel_rive_animation_set_direction(LinearAnimationInstance *anim, int32_t direction) {
  anim->direction(direction < 0 ? -1 : 1);
}

// --- State machine ---

StateMachineInstance *lintel_rive_state_machine_new(LintelRiveArtboard *a, const char *name) {
  return a->artboard->stateMachineNamed(name).release();
}

void lintel_rive_state_machine_free(StateMachineInstance *sm) { delete sm; }

// Returns 1 while it needs more frames.
bool lintel_rive_state_machine_advance(StateMachineInstance *sm, float secs) {
  return sm->advanceAndApply(secs);
}

size_t lintel_rive_state_machine_state_changed_count(StateMachineInstance *sm) {
  return sm->stateChangedCount();
}

// As the web runtime names states: entry, exit, any, or the animation's name.
const char *lintel_rive_state_machine_state_changed_name(StateMachineInstance *sm, size_t i) {
  const LayerState *s = sm->stateChangedByIndex(i);
  if (!s)
    return out("unknown");
  if (s->is<EntryState>())
    return out("entry");
  if (s->is<ExitState>())
    return out("exit");
  if (s->is<AnyState>())
    return out("any");
  if (s->is<AnimationState>()) {
    auto anim = s->as<AnimationState>()->animation();
    return out(anim ? anim->name() : "unknown");
  }
  return out("unknown");
}

size_t lintel_rive_state_machine_event_count(StateMachineInstance *sm) {
  return sm->reportedEventCount();
}

// One reported event as JSON: { type (0 general, 1 open URL), name, delay, url, target,
// properties }, as rive-react-native gives it.
const char *lintel_rive_state_machine_event_json(StateMachineInstance *sm, size_t i) {
  const EventReport report = sm->reportedEventAt(i);
  Event *e = report.event();
  std::string o = "{\"type\":";
  bool openUrl = e->is<OpenUrlEvent>();
  o += openUrl ? "1" : "0";
  o += ",\"name\":";
  json_string(o, e->name());
  o += ",\"delay\":";
  json_number(o, report.secondsDelay());
  if (openUrl) {
    auto u = e->as<OpenUrlEvent>();
    o += ",\"url\":";
    json_string(o, u->url());
    static const char *targets[] = {"_blank", "_parent", "_self", "_top"};
    uint32_t t = u->targetValue();
    o += ",\"target\":";
    json_string(o, t < 4 ? targets[t] : "_blank");
  }
  o += ",\"properties\":{";
  bool first = true;
  for (auto child : e->children()) {
    std::string value;
    if (child->is<CustomPropertyBoolean>()) {
      value = child->as<CustomPropertyBoolean>()->propertyValue() ? "true" : "false";
    } else if (child->is<CustomPropertyNumber>()) {
      json_number(value, child->as<CustomPropertyNumber>()->propertyValue());
    } else if (child->is<CustomPropertyString>()) {
      json_string(value, child->as<CustomPropertyString>()->propertyValue());
    } else {
      continue;
    }
    if (!first)
      o += ',';
    first = false;
    json_string(o, child->name());
    o += ':';
    o += value;
  }
  o += "}}";
  return out(std::move(o));
}

// Inputs. Each returns false when the state machine has no input with that name and type.
bool lintel_rive_state_machine_set_bool(StateMachineInstance *sm, const char *name, bool v) {
  auto input = sm->getBool(name);
  if (input)
    input->value(v);
  return input != nullptr;
}
bool lintel_rive_state_machine_set_number(StateMachineInstance *sm, const char *name, float v) {
  auto input = sm->getNumber(name);
  if (input)
    input->value(v);
  return input != nullptr;
}
bool lintel_rive_state_machine_fire(StateMachineInstance *sm, const char *name) {
  auto input = sm->getTrigger(name);
  if (input)
    input->fire();
  return input != nullptr;
}

// Pointer in artboard coordinates. phase: 0 down, 1 move, 2 up, 3 exit. Returns
// rive::HitResult (0 none, 1 hit, 2 hit opaque).
int32_t lintel_rive_state_machine_pointer(StateMachineInstance *sm, int32_t phase, float x, float y,
                                          int32_t id) {
  Vec2D p(x, y);
  HitResult r = HitResult::none;
  switch (phase) {
  case 0:
    r = sm->pointerDown(p, id);
    break;
  case 1:
    r = sm->pointerMove(p, 0, id);
    break;
  case 2:
    r = sm->pointerUp(p, id);
    break;
  default:
    r = sm->pointerExit(p, id);
    break;
  }
  return static_cast<int32_t>(r);
}

} // extern "C"
