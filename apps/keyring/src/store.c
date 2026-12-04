#include "keyring.h"

#include <errno.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>

static guint64 now_secs(void) {
    gint64 t = g_get_real_time();
    return t > 0 ? (guint64)(t / G_USEC_PER_SEC) : 0;
}

char *kr_default_store_path(void) {
    const char *env = g_getenv("OATH_KEYRING_FILE");
    if (env && env[0] != '\0') {
        return g_strdup(env);
    }
    return g_build_filename(g_get_user_data_dir(), "keyring", "secrets.ini", NULL);
}

char *kr_slug(const char *raw, const char *fallback) {
    GString *out = g_string_new(NULL);
    if (raw) {
        for (const char *p = raw; *p && out->len < 64; p++) {
            unsigned char c = (unsigned char)*p;
            if (g_ascii_isalnum(c) || c == '_') {
                g_string_append_c(out, (char)c);
            } else if (out->len > 0 && out->str[out->len - 1] != '_') {
                g_string_append_c(out, '_');
            }
        }
    }
    while (out->len > 0 && out->str[out->len - 1] == '_') {
        g_string_truncate(out, out->len - 1);
    }
    if (out->len == 0) {
        g_string_assign(out, fallback ? fallback : "default");
    }
    return g_string_free(out, FALSE);
}

static GHashTable *attrs_clone(GHashTable *src) {
    GHashTable *dst = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, g_free);
    if (!src) return dst;
    GHashTableIter it;
    gpointer k, v;
    g_hash_table_iter_init(&it, src);
    while (g_hash_table_iter_next(&it, &k, &v)) {
        g_hash_table_insert(dst, g_strdup((const char *)k), g_strdup((const char *)v));
    }
    return dst;
}

gboolean kr_attrs_match(GHashTable *item_attrs, GHashTable *query) {
    if (!query || g_hash_table_size(query) == 0) return TRUE;
    if (!item_attrs) return FALSE;
    GHashTableIter it;
    gpointer k, v;
    g_hash_table_iter_init(&it, query);
    while (g_hash_table_iter_next(&it, &k, &v)) {
        const char *got = g_hash_table_lookup(item_attrs, k);
        if (!got || g_strcmp0(got, (const char *)v) != 0) return FALSE;
    }
    return TRUE;
}

gboolean kr_attrs_equal(GHashTable *a, GHashTable *b) {
    guint sa = a ? g_hash_table_size(a) : 0;
    guint sb = b ? g_hash_table_size(b) : 0;
    if (sa != sb) return FALSE;
    return kr_attrs_match(a, b);
}

static void item_free(gpointer ptr) {
    KrItem *it = (KrItem *)ptr;
    if (!it) return;
    g_free(it->col_id);
    g_free(it->path);
    g_free(it->label);
    g_free(it->type);
    g_free(it->content_type);
    if (it->secret) {
        kr_wipe(it->secret, it->secret_len);
        g_free(it->secret);
    }
    if (it->attrs) g_hash_table_unref(it->attrs);
    g_free(it);
}

static void col_free(gpointer ptr) {
    KrCollection *c = (KrCollection *)ptr;
    if (!c) return;
    g_free(c->id);
    g_free(c->path);
    g_free(c->label);
    if (c->items) g_ptr_array_unref(c->items);
    g_free(c);
}

static void alias_free(gpointer ptr) {
    KrAlias *a = (KrAlias *)ptr;
    if (!a) return;
    g_free(a->name);
    g_free(a->path);
    g_free(a->col_id);
    g_free(a);
}

KrStore *kr_store_new(const char *file_path) {
    KrStore *s = g_new0(KrStore, 1);
    s->file_path = file_path ? g_strdup(file_path) : kr_default_store_path();
    s->next_id = 1;
    s->collections = g_ptr_array_new_with_free_func(col_free);
    s->aliases = g_ptr_array_new_with_free_func(alias_free);
    return s;
}

void kr_store_free(KrStore *s) {
    if (!s) return;
    g_free(s->file_path);
    g_ptr_array_unref(s->collections);
    g_ptr_array_unref(s->aliases);
    g_free(s);
}

KrCollection *kr_store_col_by_id(KrStore *s, const char *id) {
    if (!s || !id) return NULL;
    for (guint i = 0; i < s->collections->len; i++) {
        KrCollection *c = g_ptr_array_index(s->collections, i);
        if (g_strcmp0(c->id, id) == 0) return c;
    }
    return NULL;
}

KrAlias *kr_store_alias(KrStore *s, const char *name) {
    if (!s || !name) return NULL;
    for (guint i = 0; i < s->aliases->len; i++) {
        KrAlias *a = g_ptr_array_index(s->aliases, i);
        if (g_strcmp0(a->name, name) == 0) return a;
    }
    return NULL;
}

KrCollection *kr_store_col_by_path(KrStore *s, const char *path) {
    if (!s || !path) return NULL;
    if (g_str_has_prefix(path, KR_PATH_COL)) {
        const char *id = path + strlen(KR_PATH_COL);
        if (strchr(id, '/') != NULL) return NULL;
        return kr_store_col_by_id(s, id);
    }
    if (g_str_has_prefix(path, KR_PATH_ALIAS)) {
        const char *name = path + strlen(KR_PATH_ALIAS);
        if (strchr(name, '/') != NULL) return NULL;
        KrAlias *a = kr_store_alias(s, name);
        return a ? kr_store_col_by_id(s, a->col_id) : NULL;
    }
    return NULL;
}

KrItem *kr_store_item_by_path(KrStore *s, const char *path, KrCollection **col_out) {
    if (!s || !path) return NULL;
    for (guint i = 0; i < s->collections->len; i++) {
        KrCollection *c = g_ptr_array_index(s->collections, i);
        for (guint j = 0; j < c->items->len; j++) {
            KrItem *it = g_ptr_array_index(c->items, j);
            if (g_strcmp0(it->path, path) == 0) {
                if (col_out) *col_out = c;
                return it;
            }
        }
    }
    return NULL;
}

KrCollection *kr_store_add_col(KrStore *s, const char *label, const char *hint) {
    char *base = kr_slug((hint && hint[0]) ? hint : label, "collection");
    char *id = g_strdup(base);
    for (guint n = 2; kr_store_col_by_id(s, id) != NULL; n++) {
        g_free(id);
        id = g_strdup_printf("%s_%u", base, n);
    }
    g_free(base);

    guint64 now = now_secs();
    KrCollection *c = g_new0(KrCollection, 1);
    c->id = id;
    c->path = g_strconcat(KR_PATH_COL, c->id, NULL);
    c->label = g_strdup((label && label[0]) ? label : c->id);
    c->created = now;
    c->modified = now;
    c->items = g_ptr_array_new_with_free_func(item_free);
    g_ptr_array_add(s->collections, c);
    return c;
}

gboolean kr_store_del_col(KrStore *s, KrCollection *col) {
    if (!s || !col) return FALSE;
    for (guint i = s->aliases->len; i > 0; i--) {
        KrAlias *a = g_ptr_array_index(s->aliases, i - 1);
        if (g_strcmp0(a->col_id, col->id) == 0) {
            g_ptr_array_remove_index(s->aliases, i - 1);
        }
    }
    return g_ptr_array_remove(s->collections, col);
}

KrAlias *kr_store_set_alias(KrStore *s, const char *name, KrCollection *col) {
    if (!s || !name || !name[0] || !col) return NULL;
    char *slug = kr_slug(name, "default");
    KrAlias *a = kr_store_alias(s, slug);
    if (a) {
        g_free(a->col_id);
        a->col_id = g_strdup(col->id);
        g_free(slug);
        return a;
    }
    a = g_new0(KrAlias, 1);
    a->name = slug;
    a->path = g_strconcat(KR_PATH_ALIAS, slug, NULL);
    a->col_id = g_strdup(col->id);
    g_ptr_array_add(s->aliases, a);
    return a;
}

void kr_store_del_alias(KrStore *s, const char *name) {
    KrAlias *a = kr_store_alias(s, name);
    if (a) g_ptr_array_remove(s->aliases, a);
}

void kr_item_set_secret(KrItem *it, const guint8 *secret, gsize len, const char *ctype) {
    if (it->secret) {
        kr_wipe(it->secret, it->secret_len);
        g_free(it->secret);
    }
    it->secret = len > 0 ? g_memdup2(secret, len) : g_malloc0(1);
    it->secret_len = len;
    g_free(it->content_type);
    it->content_type = g_strdup((ctype && ctype[0]) ? ctype : "text/plain");
    it->modified = now_secs();
}

void kr_item_set_attrs(KrItem *it, GHashTable *attrs) {
    if (it->attrs) g_hash_table_unref(it->attrs);
    it->attrs = attrs_clone(attrs);
    it->modified = now_secs();
}

void kr_item_set_label(KrItem *it, const char *label) {
    g_free(it->label);
    it->label = g_strdup(label ? label : "");
    it->modified = now_secs();
}

void kr_item_set_type(KrItem *it, const char *type) {
    g_free(it->type);
    it->type = g_strdup((type && type[0]) ? type : KR_TYPE_GENERIC);
    it->modified = now_secs();
}

KrItem *kr_store_put_item(
    KrStore *s, KrCollection *col,
    const char *label, const char *type, GHashTable *attrs,
    const guint8 *secret, gsize secret_len, const char *content_type,
    gboolean replace, gboolean *replaced_out) {
    if (replaced_out) *replaced_out = FALSE;
    if (replace && attrs && g_hash_table_size(attrs) > 0) {
        for (guint i = 0; i < col->items->len; i++) {
            KrItem *existing = g_ptr_array_index(col->items, i);
            if (kr_attrs_equal(existing->attrs, attrs)) {
                kr_item_set_label(existing, label);
                kr_item_set_type(existing, type);
                kr_item_set_secret(existing, secret, secret_len, content_type);
                col->modified = existing->modified;
                if (replaced_out) *replaced_out = TRUE;
                return existing;
            }
        }
    }

    guint64 now = now_secs();
    KrItem *it = g_new0(KrItem, 1);
    it->id = s->next_id++;
    it->col_id = g_strdup(col->id);
    it->path = g_strdup_printf("%s%s/%" G_GUINT64_FORMAT, KR_PATH_COL, col->id, it->id);
    it->label = g_strdup(label ? label : "");
    it->type = g_strdup((type && type[0]) ? type : KR_TYPE_GENERIC);
    it->content_type = g_strdup((content_type && content_type[0]) ? content_type : "text/plain");
    it->secret = secret_len > 0 ? g_memdup2(secret, secret_len) : g_malloc0(1);
    it->secret_len = secret_len;
    it->attrs = attrs_clone(attrs);
    it->created = now;
    it->modified = now;
    col->modified = now;
    g_ptr_array_add(col->items, it);
    return it;
}

gboolean kr_store_del_item(KrCollection *col, KrItem *item) {
    if (!col || !item) return FALSE;
    gboolean ok = g_ptr_array_remove(col->items, item);
    if (ok) col->modified = now_secs();
    return ok;
}

void kr_store_ensure_default(KrStore *s) {
    if (s->collections->len > 0) return;
    KrCollection *c = kr_store_add_col(s, "Default keyring", "login");
    kr_store_set_alias(s, "default", c);
}

static gint cmp_str_ptr(gconstpointer a, gconstpointer b) {
    return g_strcmp0(*(const char *const *)a, *(const char *const *)b);
}

gboolean kr_store_save(KrStore *s, GError **err) {
    char *dir = g_path_get_dirname(s->file_path);
    if (g_mkdir_with_parents(dir, 0700) != 0) {
        int e = errno;
        g_set_error(err, G_FILE_ERROR, g_file_error_from_errno(e),
                    "mkdir %s: %s", dir, g_strerror(e));
        g_free(dir);
        return FALSE;
    }
    (void)chmod(dir, 0700);
    g_free(dir);

    GKeyFile *kf = g_key_file_new();
    g_key_file_set_integer(kf, "meta", "version", 1);
    g_key_file_set_uint64(kf, "meta", "next_id", s->next_id);

    for (guint i = 0; i < s->aliases->len; i++) {
        KrAlias *a = g_ptr_array_index(s->aliases, i);
        g_key_file_set_string(kf, "aliases", a->name, a->col_id);
    }

    for (guint i = 0; i < s->collections->len; i++) {
        KrCollection *c = g_ptr_array_index(s->collections, i);
        char *cg = g_strconcat("collection:", c->id, NULL);
        g_key_file_set_string(kf, cg, "label", c->label);
        g_key_file_set_uint64(kf, cg, "created", c->created);
        g_key_file_set_uint64(kf, cg, "modified", c->modified);
        g_free(cg);

        for (guint j = 0; j < c->items->len; j++) {
            KrItem *it = g_ptr_array_index(c->items, j);
            char *ig = g_strdup_printf("item:%s:%" G_GUINT64_FORMAT, c->id, it->id);
            g_key_file_set_string(kf, ig, "label", it->label);
            g_key_file_set_string(kf, ig, "type", it->type);
            g_key_file_set_string(kf, ig, "content_type", it->content_type);
            char *b64 = it->secret_len > 0
                ? g_base64_encode(it->secret, it->secret_len)
                : g_strdup("");
            g_key_file_set_string(kf, ig, "secret_b64", b64);
            kr_wipe(b64, strlen(b64));
            g_free(b64);
            g_key_file_set_uint64(kf, ig, "created", it->created);
            g_key_file_set_uint64(kf, ig, "modified", it->modified);

            GPtrArray *keys = g_ptr_array_new();
            GHashTableIter hit;
            gpointer k, v;
            g_hash_table_iter_init(&hit, it->attrs);
            while (g_hash_table_iter_next(&hit, &k, &v)) {
                g_ptr_array_add(keys, k);
            }
            g_ptr_array_sort(keys, cmp_str_ptr);
            g_key_file_set_uint64(kf, ig, "attr_count", keys->len);
            for (guint a = 0; a < keys->len; a++) {
                const char *ak = g_ptr_array_index(keys, a);
                const char *av = g_hash_table_lookup(it->attrs, ak);
                char *kn = g_strdup_printf("attr_k_%u", a);
                char *vn = g_strdup_printf("attr_v_%u", a);
                g_key_file_set_string(kf, ig, kn, ak);
                g_key_file_set_string(kf, ig, vn, av ? av : "");
                g_free(kn);
                g_free(vn);
            }
            g_ptr_array_unref(keys);
            g_free(ig);
        }
    }

    gsize len = 0;
    char *data = g_key_file_to_data(kf, &len, err);
    g_key_file_unref(kf);
    if (!data) return FALSE;

    gboolean ok = g_file_set_contents_full(
        s->file_path, data, (gssize)len,
        G_FILE_SET_CONTENTS_CONSISTENT, 0600, err);
    kr_wipe(data, len);
    g_free(data);
    return ok;
}

static char *kf_str(GKeyFile *kf, const char *group, const char *key, const char *def) {
    char *v = g_key_file_get_string(kf, group, key, NULL);
    return v ? v : g_strdup(def);
}

static guint64 kf_u64(GKeyFile *kf, const char *group, const char *key, guint64 def) {
    GError *e = NULL;
    guint64 v = g_key_file_get_uint64(kf, group, key, &e);
    if (e) {
        g_error_free(e);
        return def;
    }
    return v;
}

gboolean kr_store_load(KrStore *s, GError **err) {
    char *dir = g_path_get_dirname(s->file_path);
    (void)g_mkdir_with_parents(dir, 0700);
    (void)chmod(dir, 0700);
    g_free(dir);

    char *raw = NULL;
    gsize raw_len = 0;
    GError *rerr = NULL;
    if (!g_file_get_contents(s->file_path, &raw, &raw_len, &rerr)) {
        if (g_error_matches(rerr, G_FILE_ERROR, G_FILE_ERROR_NOENT)) {
            g_error_free(rerr);
            return TRUE;
        }
        g_propagate_error(err, rerr);
        return FALSE;
    }

    GKeyFile *kf = g_key_file_new();
    gboolean parsed = g_key_file_load_from_data(kf, raw, raw_len, G_KEY_FILE_NONE, err);
    kr_wipe(raw, raw_len);
    g_free(raw);
    if (!parsed) {
        g_key_file_unref(kf);
        return FALSE;
    }

    s->next_id = MAX(1, kf_u64(kf, "meta", "next_id", 1));

    gsize ngroups = 0;
    char **groups = g_key_file_get_groups(kf, &ngroups);

    /* Pass 1: collections. */
    for (gsize i = 0; i < ngroups; i++) {
        if (!g_str_has_prefix(groups[i], "collection:")) continue;
        const char *cid = groups[i] + strlen("collection:");
        if (!cid[0]) continue;
        char *slug = kr_slug(cid, "collection");
        if (kr_store_col_by_id(s, slug)) {
            g_free(slug);
            continue;
        }
        KrCollection *c = g_new0(KrCollection, 1);
        c->id = slug;
        c->path = g_strconcat(KR_PATH_COL, c->id, NULL);
        c->label = kf_str(kf, groups[i], "label", c->id);
        c->created = kf_u64(kf, groups[i], "created", now_secs());
        c->modified = kf_u64(kf, groups[i], "modified", c->created);
        c->items = g_ptr_array_new_with_free_func(item_free);
        g_ptr_array_add(s->collections, c);
    }

    /* Pass 2: items. */
    for (gsize i = 0; i < ngroups; i++) {
        if (!g_str_has_prefix(groups[i], "item:")) continue;
        const char *rest = groups[i] + strlen("item:");
        const char *colon = strchr(rest, ':');
        if (!colon || colon == rest || !colon[1]) continue;
        char *cid = g_strndup(rest, (gsize)(colon - rest));
        KrCollection *c = kr_store_col_by_id(s, cid);
        g_free(cid);
        if (!c) continue;

        char *end = NULL;
        guint64 id = g_ascii_strtoull(colon + 1, &end, 10);
        if (!end || *end != '\0' || id == 0) continue;
        if (id >= s->next_id) s->next_id = id + 1;

        KrItem *it = g_new0(KrItem, 1);
        it->id = id;
        it->col_id = g_strdup(c->id);
        it->path = g_strdup_printf("%s%s/%" G_GUINT64_FORMAT, KR_PATH_COL, c->id, it->id);
        it->label = kf_str(kf, groups[i], "label", "");
        it->type = kf_str(kf, groups[i], "type", KR_TYPE_GENERIC);
        it->content_type = kf_str(kf, groups[i], "content_type", "text/plain");
        it->created = kf_u64(kf, groups[i], "created", c->created);
        it->modified = kf_u64(kf, groups[i], "modified", it->created);

        char *b64 = kf_str(kf, groups[i], "secret_b64", "");
        if (b64[0] != '\0') {
            it->secret = g_base64_decode(b64, &it->secret_len);
        } else {
            it->secret = g_malloc0(1);
            it->secret_len = 0;
        }
        kr_wipe(b64, strlen(b64));
        g_free(b64);

        it->attrs = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, g_free);
        guint64 ac = kf_u64(kf, groups[i], "attr_count", 0);
        for (guint64 a = 0; a < ac && a < 4096; a++) {
            char *kn = g_strdup_printf("attr_k_%" G_GUINT64_FORMAT, a);
            char *vn = g_strdup_printf("attr_v_%" G_GUINT64_FORMAT, a);
            char *ak = g_key_file_get_string(kf, groups[i], kn, NULL);
            char *av = g_key_file_get_string(kf, groups[i], vn, NULL);
            if (ak) {
                g_hash_table_insert(it->attrs, ak, av ? av : g_strdup(""));
            } else {
                g_free(av);
            }
            g_free(kn);
            g_free(vn);
        }
        g_ptr_array_add(c->items, it);
    }

    /* Pass 3: aliases. */
    if (g_key_file_has_group(kf, "aliases")) {
        gsize nkeys = 0;
        char **keys = g_key_file_get_keys(kf, "aliases", &nkeys, NULL);
        for (gsize i = 0; i < nkeys; i++) {
            char *cid = g_key_file_get_string(kf, "aliases", keys[i], NULL);
            KrCollection *c = cid ? kr_store_col_by_id(s, cid) : NULL;
            if (c) kr_store_set_alias(s, keys[i], c);
            g_free(cid);
        }
        g_strfreev(keys);
    }

    g_strfreev(groups);
    g_key_file_unref(kf);
    return TRUE;
}
