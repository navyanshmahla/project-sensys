#include <lean/lean.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// Thin C bridge between Rust and the Lean kernel. Each handle owns one reference
// to a decoded Lean `KernelState`; no JSON snapshot is kept or re-parsed here.
//
// Concurrency: the handle table is guarded by `g_table_lock`, held only while
// reading or updating entries, never across Lean calls. The caller guarantees a
// handle is used by one thread at a time (Rust `&mut self`), so different
// kernels run Lean code in parallel.

extern lean_object *initialize_mael_x2dformal_MaelFormal_FFI(uint8_t builtin);
extern lean_object *mael_lean_new_state(lean_object *input_json);
extern lean_object *mael_lean_append_event(lean_object *state, lean_object *event_json);
extern lean_object *mael_lean_decide(lean_object *state, lean_object *event_json);

#define MAEL_OK 0
#define MAEL_ERR 2

static const char MAEL_ERROR_STRING[] = "__mael_error__";

typedef struct {
  uint64_t id;
  lean_object *state;
} mael_handle_entry;

static mael_handle_entry *g_entries = NULL;
static size_t g_entries_len = 0;
static size_t g_entries_cap = 0;
static uint64_t g_next_handle = 1;
static pthread_mutex_t g_table_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_once_t g_init_once = PTHREAD_ONCE_INIT;
static uint8_t g_init_status = MAEL_ERR;

static lean_object *mael_string_from_bytes(const uint8_t *bytes, size_t len) {
  return lean_mk_string_from_bytes((const char *)bytes, len);
}

// Caller holds `g_table_lock`.
static mael_handle_entry *mael_find_handle(uint64_t handle) {
  for (size_t i = 0; i < g_entries_len; i++) {
    if (g_entries[i].id == handle) {
      return &g_entries[i];
    }
  }
  return NULL;
}

static lean_object *mael_handle_state(uint64_t handle) {
  pthread_mutex_lock(&g_table_lock);
  mael_handle_entry *entry = mael_find_handle(handle);
  lean_object *state = entry == NULL ? NULL : entry->state;
  pthread_mutex_unlock(&g_table_lock);
  return state;
}

static int mael_insert_handle(lean_object *state, uint64_t *out_handle) {
  pthread_mutex_lock(&g_table_lock);
  if (g_entries_len == g_entries_cap) {
    size_t next_cap = g_entries_cap == 0 ? 16 : g_entries_cap * 2;
    mael_handle_entry *next =
        (mael_handle_entry *)realloc(g_entries, next_cap * sizeof(mael_handle_entry));
    if (next == NULL) {
      pthread_mutex_unlock(&g_table_lock);
      return 0;
    }
    g_entries = next;
    g_entries_cap = next_cap;
  }

  mael_handle_entry *entry = &g_entries[g_entries_len++];
  entry->id = g_next_handle++;
  entry->state = state;
  *out_handle = entry->id;
  pthread_mutex_unlock(&g_table_lock);
  return 1;
}

// Consumes `option`. Returns the owned payload of `some`, or NULL for `none`.
static lean_object *mael_take_some(lean_object *option) {
  if (lean_is_scalar(option)) {
    return NULL;
  }
  lean_object *value = lean_ctor_get(option, 0);
  lean_inc_ref(value);
  lean_dec_ref(option);
  return value;
}

static void mael_initialize(void) {
  lean_object *res = initialize_mael_x2dformal_MaelFormal_FFI(1);
  if (lean_io_result_is_error(res)) {
    lean_dec_ref(res);
    return;
  }
  lean_dec_ref(res);
  lean_io_mark_end_initialization();
  g_init_status = MAEL_OK;
}

uint8_t mael_kernel_global_init(void) {
  pthread_once(&g_init_once, mael_initialize);
  return g_init_status;
}

uint8_t mael_kernel_new(const uint8_t *input_json, size_t input_len, uint64_t *out_handle) {
  if (mael_kernel_global_init() != MAEL_OK) {
    return MAEL_ERR;
  }

  lean_object *state = mael_take_some(mael_lean_new_state(mael_string_from_bytes(input_json, input_len)));
  if (state == NULL) {
    return MAEL_ERR;
  }
  if (!mael_insert_handle(state, out_handle)) {
    lean_dec_ref(state);
    return MAEL_ERR;
  }
  return MAEL_OK;
}

uint8_t mael_kernel_append_event(uint64_t handle, const uint8_t *event_json, size_t event_len) {
  lean_object *state = mael_handle_state(handle);
  if (state == NULL) {
    return MAEL_ERR;
  }

  // Keep our reference so a decode failure leaves the handle intact.
  lean_inc_ref(state);
  lean_object *next =
      mael_take_some(mael_lean_append_event(state, mael_string_from_bytes(event_json, event_len)));
  if (next == NULL) {
    return MAEL_ERR;
  }

  pthread_mutex_lock(&g_table_lock);
  mael_handle_entry *entry = mael_find_handle(handle);
  if (entry != NULL) {
    entry->state = next;
  }
  pthread_mutex_unlock(&g_table_lock);
  lean_dec_ref(entry != NULL ? state : next);
  return entry != NULL ? MAEL_OK : MAEL_ERR;
}

uint8_t mael_kernel_decide(uint64_t handle, const uint8_t *event_json, size_t event_len,
                           uint8_t **out_certificate_json, size_t *out_certificate_len) {
  lean_object *state = mael_handle_state(handle);
  if (state == NULL) {
    return MAEL_ERR;
  }

  lean_inc_ref(state);
  lean_object *result = mael_lean_decide(state, mael_string_from_bytes(event_json, event_len));
  size_t len = lean_string_size(result) - 1;
  const char *bytes = lean_string_cstr(result);
  if (len == sizeof(MAEL_ERROR_STRING) - 1 && memcmp(bytes, MAEL_ERROR_STRING, len) == 0) {
    lean_dec_ref(result);
    return MAEL_ERR;
  }

  uint8_t *copy = (uint8_t *)malloc(len == 0 ? 1 : len);
  if (copy == NULL) {
    lean_dec_ref(result);
    return MAEL_ERR;
  }
  memcpy(copy, bytes, len);
  lean_dec_ref(result);
  *out_certificate_json = copy;
  *out_certificate_len = len;
  return MAEL_OK;
}

void mael_kernel_free(uint64_t handle) {
  lean_object *state = NULL;
  pthread_mutex_lock(&g_table_lock);
  for (size_t i = 0; i < g_entries_len; i++) {
    if (g_entries[i].id == handle) {
      state = g_entries[i].state;
      g_entries[i] = g_entries[g_entries_len - 1];
      g_entries_len--;
      break;
    }
  }
  pthread_mutex_unlock(&g_table_lock);
  if (state != NULL) {
    lean_dec_ref(state);
  }
}

void mael_kernel_free_bytes(uint8_t *ptr, size_t len) {
  (void)len;
  free(ptr);
}
