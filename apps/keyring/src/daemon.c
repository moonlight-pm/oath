#include "keyring.h"

#include <glib-unix.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

typedef struct {
    guint64 id;
    char *path;
    char *sender;
    gboolean encrypted;
    guint8 aes_key[16];
    guint reg_id;
} KrSession;

typedef struct {
    GDBusConnection *conn;
    GMainLoop *loop;
    GDBusNodeInfo *node_info;
    GDBusInterfaceInfo *iface_service;
    GDBusInterfaceInfo *iface_collection;
    GDBusInterfaceInfo *iface_item;
    GDBusInterfaceInfo *iface_session;
    KrStore *store;
    GPtrArray *sessions;
    guint64 next_sess_id;
    guint service_reg_id;
    guint noc_sub_id;
    guint owner_id;
    gboolean acquired;
    int exit_code;
} KrDaemon;

static const char INTROSPECTION_XML[] =
    "<node>"
    "  <interface name='org.freedesktop.Secret.Service'>"
    "    <method name='OpenSession'>"
    "      <arg name='algorithm' type='s' direction='in'/>"
    "      <arg name='input' type='v' direction='in'/>"
    "      <arg name='output' type='v' direction='out'/>"
    "      <arg name='result' type='o' direction='out'/>"
    "    </method>"
    "    <method name='CreateCollection'>"
    "      <arg name='properties' type='a{sv}' direction='in'/>"
    "      <arg name='alias' type='s' direction='in'/>"
    "      <arg name='collection' type='o' direction='out'/>"
    "      <arg name='prompt' type='o' direction='out'/>"
    "    </method>"
    "    <method name='SearchItems'>"
    "      <arg name='attributes' type='a{ss}' direction='in'/>"
    "      <arg name='unlocked' type='ao' direction='out'/>"
    "      <arg name='locked' type='ao' direction='out'/>"
    "    </method>"
    "    <method name='Unlock'>"
    "      <arg name='objects' type='ao' direction='in'/>"
    "      <arg name='unlocked' type='ao' direction='out'/>"
    "      <arg name='prompt' type='o' direction='out'/>"
    "    </method>"
    "    <method name='Lock'>"
    "      <arg name='objects' type='ao' direction='in'/>"
    "      <arg name='locked' type='ao' direction='out'/>"
    "      <arg name='prompt' type='o' direction='out'/>"
    "    </method>"
    "    <method name='GetSecrets'>"
    "      <arg name='items' type='ao' direction='in'/>"
    "      <arg name='session' type='o' direction='in'/>"
    "      <arg name='secrets' type='a{o(oayays)}' direction='out'/>"
    "    </method>"
    "    <method name='ReadAlias'>"
    "      <arg name='name' type='s' direction='in'/>"
    "      <arg name='collection' type='o' direction='out'/>"
    "    </method>"
    "    <method name='SetAlias'>"
    "      <arg name='name' type='s' direction='in'/>"
    "      <arg name='collection' type='o' direction='in'/>"
    "    </method>"
    "    <signal name='CollectionCreated'>"
    "      <arg name='collection' type='o'/>"
    "    </signal>"
    "    <signal name='CollectionDeleted'>"
    "      <arg name='collection' type='o'/>"
    "    </signal>"
    "    <signal name='CollectionChanged'>"
    "      <arg name='collection' type='o'/>"
    "    </signal>"
    "    <property name='Collections' type='ao' access='read'/>"
    "  </interface>"
    "  <interface name='org.freedesktop.Secret.Collection'>"
    "    <method name='Delete'>"
    "      <arg name='prompt' type='o' direction='out'/>"
    "    </method>"
    "    <method name='SearchItems'>"
    "      <arg name='attributes' type='a{ss}' direction='in'/>"
    "      <arg name='results' type='ao' direction='out'/>"
    "    </method>"
    "    <method name='CreateItem'>"
    "      <arg name='properties' type='a{sv}' direction='in'/>"
    "      <arg name='secret' type='(oayays)' direction='in'/>"
    "      <arg name='replace' type='b' direction='in'/>"
    "      <arg name='item' type='o' direction='out'/>"
    "      <arg name='prompt' type='o' direction='out'/>"
    "    </method>"
    "    <signal name='ItemCreated'>"
    "      <arg name='item' type='o'/>"
    "    </signal>"
    "    <signal name='ItemDeleted'>"
    "      <arg name='item' type='o'/>"
    "    </signal>"
    "    <signal name='ItemChanged'>"
    "      <arg name='item' type='o'/>"
    "    </signal>"
    "    <property name='Items' type='ao' access='read'/>"
    "    <property name='Label' type='s' access='readwrite'/>"
    "    <property name='Locked' type='b' access='read'/>"
    "    <property name='Created' type='t' access='read'/>"
    "    <property name='Modified' type='t' access='read'/>"
    "  </interface>"
    "  <interface name='org.freedesktop.Secret.Item'>"
    "    <method name='Delete'>"
    "      <arg name='prompt' type='o' direction='out'/>"
    "    </method>"
    "    <method name='GetSecret'>"
    "      <arg name='session' type='o' direction='in'/>"
    "      <arg name='secret' type='(oayays)' direction='out'/>"
    "    </method>"
    "    <method name='SetSecret'>"
    "      <arg name='secret' type='(oayays)' direction='in'/>"
    "    </method>"
    "    <property name='Locked' type='b' access='read'/>"
    "    <property name='Attributes' type='a{ss}' access='readwrite'/>"
    "    <property name='Label' type='s' access='readwrite'/>"
    "    <property name='Type' type='s' access='readwrite'/>"
    "    <property name='Created' type='t' access='read'/>"
    "    <property name='Modified' type='t' access='read'/>"
    "  </interface>"
    "  <interface name='org.freedesktop.Secret.Session'>"
    "    <method name='Close'/>"
    "  </interface>"
    "</node>";

static GVariant *bytes_to_var(const guint8 *data, gsize len) {
    GBytes *b = g_bytes_new(data ? data : (const guint8 *)"", len);
    GVariant *v = g_variant_new_from_bytes(G_VARIANT_TYPE("ay"), b, TRUE);
    g_bytes_unref(b);
    return v;
}

static GHashTable *attrs_from_var(GVariant *v) {
    GHashTable *ht = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, g_free);
    if (!v || !g_variant_is_of_type(v, G_VARIANT_TYPE("a{ss}"))) return ht;
    GVariantIter iter;
    const char *k = NULL, *val = NULL;
    g_variant_iter_init(&iter, v);
    while (g_variant_iter_next(&iter, "{&s&s}", &k, &val)) {
        g_hash_table_insert(ht, g_strdup(k), g_strdup(val));
    }
    return ht;
}

static GVariant *attrs_to_var(GHashTable *ht) {
    GVariantBuilder b;
    g_variant_builder_init(&b, G_VARIANT_TYPE("a{ss}"));
    if (ht) {
        GHashTableIter it;
        gpointer k, v;
        g_hash_table_iter_init(&it, ht);
        while (g_hash_table_iter_next(&it, &k, &v)) {
            g_variant_builder_add(&b, "{ss}", (const char *)k, (const char *)v);
        }
    }
    return g_variant_builder_end(&b);
}

static void session_free(gpointer ptr) {
    KrSession *sess = (KrSession *)ptr;
    if (!sess) return;
    kr_wipe(sess->aes_key, sizeof(sess->aes_key));
    g_free(sess->path);
    g_free(sess->sender);
    g_free(sess);
}

static KrSession *find_session(KrDaemon *d, const char *path, const char *sender) {
    if (!path) return NULL;
    for (guint i = 0; i < d->sessions->len; i++) {
        KrSession *s = g_ptr_array_index(d->sessions, i);
        if (g_strcmp0(s->path, path) == 0) {
            if (sender && g_strcmp0(s->sender, sender) != 0) return NULL;
            return s;
        }
    }
    return NULL;
}

static void unregister_session(KrDaemon *d, KrSession *s) {
    if (s->reg_id && d->conn) {
        g_dbus_connection_unregister_object(d->conn, s->reg_id);
        s->reg_id = 0;
    }
    g_ptr_array_remove(d->sessions, s);
}

static gboolean encode_secret(KrSession *sess, KrItem *it, GVariant **out_var) {
    GVariant *param_v = NULL;
    GVariant *val_v = NULL;
    if (sess->encrypted) {
        guint8 iv[16];
        guint8 *ct = NULL;
        gsize ct_len = 0;
        if (!kr_aes_encrypt(sess->aes_key, it->secret, it->secret_len, iv, &ct, &ct_len)) {
            return FALSE;
        }
        param_v = bytes_to_var(iv, sizeof(iv));
        val_v = bytes_to_var(ct, ct_len);
        g_free(ct);
    } else {
        param_v = bytes_to_var(NULL, 0);
        val_v = bytes_to_var(it->secret, it->secret_len);
    }
    *out_var = g_variant_new("(o@ay@ays)", sess->path, param_v, val_v, it->content_type);
    return TRUE;
}

static gboolean decode_secret(
    KrDaemon *d, const char *sender, GVariant *secret_v,
    guint8 **pt_out, gsize *pt_len_out, char **ctype_out,
    const char **err_name_out, const char **err_msg_out) {
    const char *sess_path = NULL;
    GVariant *param_v = NULL;
    GVariant *val_v = NULL;
    const char *ctype = NULL;
    g_variant_get(secret_v, "(&o@ay@ay&s)", &sess_path, &param_v, &val_v, &ctype);

    KrSession *sess = find_session(d, sess_path, sender);
    if (!sess) {
        g_variant_unref(param_v);
        g_variant_unref(val_v);
        *err_name_out = "org.freedesktop.Secret.Error.NoSession";
        *err_msg_out = "unknown or closed session";
        return FALSE;
    }

    gsize plen = 0, vlen = 0;
    const guint8 *pbytes = g_variant_get_fixed_array(param_v, &plen, 1);
    const guint8 *vbytes = g_variant_get_fixed_array(val_v, &vlen, 1);

    gboolean ok = FALSE;
    if (sess->encrypted) {
        if (plen != 16) {
            *err_name_out = "org.freedesktop.DBus.Error.InvalidArgs";
            *err_msg_out = "encrypted secret requires a 16-byte IV";
        } else if (!kr_aes_decrypt(sess->aes_key, pbytes, vbytes, vlen, pt_out, pt_len_out)) {
            *err_name_out = "org.freedesktop.DBus.Error.InvalidArgs";
            *err_msg_out = "failed to decrypt secret payload";
        } else {
            ok = TRUE;
        }
    } else {
        *pt_out = vlen > 0 ? g_memdup2(vbytes, vlen) : g_malloc0(1);
        *pt_len_out = vlen;
        ok = TRUE;
    }

    if (ok) {
        *ctype_out = g_strdup((ctype && ctype[0]) ? ctype : "text/plain");
    }
    g_variant_unref(param_v);
    g_variant_unref(val_v);
    return ok;
}

static void save_or_warn(KrDaemon *d) {
    GError *err = NULL;
    if (!kr_store_save(d->store, &err)) {
        fprintf(stderr, "keyring: save failed: %s\n", err ? err->message : "unknown error");
        g_clear_error(&err);
    }
}

static void emit_props_changed(
    KrDaemon *d, const char *path, const char *iface,
    const char *prop_name, GVariant *prop_val) {
    GVariantBuilder changed, invalidated;
    g_variant_builder_init(&changed, G_VARIANT_TYPE("a{sv}"));
    g_variant_builder_add(&changed, "{sv}", prop_name, prop_val);
    g_variant_builder_init(&invalidated, G_VARIANT_TYPE("as"));
    g_dbus_connection_emit_signal(
        d->conn, NULL, path,
        "org.freedesktop.DBus.Properties", "PropertiesChanged",
        g_variant_new("(sa{sv}as)", iface, &changed, &invalidated),
        NULL);
}

static GVariant *col_items_var(KrCollection *c) {
    GVariantBuilder b;
    g_variant_builder_init(&b, G_VARIANT_TYPE("ao"));
    for (guint i = 0; i < c->items->len; i++) {
        KrItem *it = g_ptr_array_index(c->items, i);
        g_variant_builder_add(&b, "o", it->path);
    }
    return g_variant_builder_end(&b);
}

static GVariant *service_cols_var(KrStore *s) {
    GVariantBuilder b;
    g_variant_builder_init(&b, G_VARIANT_TYPE("ao"));
    for (guint i = 0; i < s->collections->len; i++) {
        KrCollection *c = g_ptr_array_index(s->collections, i);
        g_variant_builder_add(&b, "o", c->path);
    }
    return g_variant_builder_end(&b);
}

static void emit_col_signal(KrDaemon *d, KrCollection *c, const char *sig, const char *item_path) {
    g_dbus_connection_emit_signal(
        d->conn, NULL, c->path,
        "org.freedesktop.Secret.Collection", sig,
        g_variant_new("(o)", item_path), NULL);
    for (guint i = 0; i < d->store->aliases->len; i++) {
        KrAlias *a = g_ptr_array_index(d->store->aliases, i);
        if (g_strcmp0(a->col_id, c->id) == 0) {
            g_dbus_connection_emit_signal(
                d->conn, NULL, a->path,
                "org.freedesktop.Secret.Collection", sig,
                g_variant_new("(o)", item_path), NULL);
        }
    }
}

static void emit_col_items_changed(KrDaemon *d, KrCollection *c) {
    emit_props_changed(d, c->path, "org.freedesktop.Secret.Collection", "Items", col_items_var(c));
    for (guint i = 0; i < d->store->aliases->len; i++) {
        KrAlias *a = g_ptr_array_index(d->store->aliases, i);
        if (g_strcmp0(a->col_id, c->id) == 0) {
            emit_props_changed(d, a->path, "org.freedesktop.Secret.Collection", "Items", col_items_var(c));
        }
    }
}

static void register_item(KrDaemon *d, KrItem *it);
static void register_collection(KrDaemon *d, KrCollection *c);
static void register_alias(KrDaemon *d, KrAlias *a);

/* ---- Session interface ---- */

static void on_session_call(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *method, GVariant *params,
    GDBusMethodInvocation *inv, gpointer ud) {
    (void)conn; (void)iface; (void)params;
    KrDaemon *d = (KrDaemon *)ud;
    if (g_strcmp0(method, "Close") == 0) {
        KrSession *s = find_session(d, path, sender);
        if (s) unregister_session(d, s);
        g_dbus_method_invocation_return_value(inv, NULL);
        return;
    }
    g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.UnknownMethod", "unknown method");
}

static const GDBusInterfaceVTable session_vtable = {
    .method_call = on_session_call,
};

/* ---- Item interface ---- */

static void on_item_call(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *method, GVariant *params,
    GDBusMethodInvocation *inv, gpointer ud) {
    (void)conn; (void)iface;
    KrDaemon *d = (KrDaemon *)ud;
    KrCollection *col = NULL;
    KrItem *it = kr_store_item_by_path(d->store, path, &col);
    if (!it || !col) {
        g_dbus_method_invocation_return_dbus_error(
            inv, "org.freedesktop.Secret.Error.NoSuchObject", "item does not exist");
        return;
    }

    if (g_strcmp0(method, "GetSecret") == 0) {
        const char *sess_path = NULL;
        g_variant_get(params, "(&o)", &sess_path);
        KrSession *sess = find_session(d, sess_path, sender);
        if (!sess) {
            g_dbus_method_invocation_return_dbus_error(
                inv, "org.freedesktop.Secret.Error.NoSession", "unknown or closed session");
            return;
        }
        GVariant *sec = NULL;
        if (!encode_secret(sess, it, &sec)) {
            g_dbus_method_invocation_return_dbus_error(
                inv, "org.freedesktop.DBus.Error.Failed", "failed to encrypt secret");
            return;
        }
        g_dbus_method_invocation_return_value(inv, g_variant_new("(@(oayays))", sec));
        return;
    }

    if (g_strcmp0(method, "SetSecret") == 0) {
        GVariant *sec_v = NULL;
        g_variant_get(params, "(@(oayays))", &sec_v);
        guint8 *pt = NULL;
        gsize pt_len = 0;
        char *ctype = NULL;
        const char *en = NULL, *em = NULL;
        if (!decode_secret(d, sender, sec_v, &pt, &pt_len, &ctype, &en, &em)) {
            g_variant_unref(sec_v);
            g_dbus_method_invocation_return_dbus_error(inv, en, em);
            return;
        }
        g_variant_unref(sec_v);
        kr_item_set_secret(it, pt, pt_len, ctype);
        kr_wipe(pt, pt_len);
        g_free(pt);
        g_free(ctype);
        save_or_warn(d);
        emit_col_signal(d, col, "ItemChanged", it->path);
        g_dbus_method_invocation_return_value(inv, NULL);
        return;
    }

    if (g_strcmp0(method, "Delete") == 0) {
        char *item_path = g_strdup(it->path);
        if (it->reg_id) {
            g_dbus_connection_unregister_object(d->conn, it->reg_id);
            it->reg_id = 0;
        }
        kr_store_del_item(col, it);
        save_or_warn(d);
        emit_col_signal(d, col, "ItemDeleted", item_path);
        emit_col_items_changed(d, col);
        g_free(item_path);
        g_dbus_method_invocation_return_value(inv, g_variant_new("(o)", "/"));
        return;
    }

    g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.UnknownMethod", "unknown method");
}

static GVariant *on_item_get_prop(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *prop, GError **err, gpointer ud) {
    (void)conn; (void)sender; (void)iface;
    KrDaemon *d = (KrDaemon *)ud;
    KrItem *it = kr_store_item_by_path(d->store, path, NULL);
    if (!it) {
        g_set_error(err, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_OBJECT, "item does not exist");
        return NULL;
    }
    if (g_strcmp0(prop, "Locked") == 0) return g_variant_new_boolean(FALSE);
    if (g_strcmp0(prop, "Attributes") == 0) return attrs_to_var(it->attrs);
    if (g_strcmp0(prop, "Label") == 0) return g_variant_new_string(it->label);
    if (g_strcmp0(prop, "Type") == 0) return g_variant_new_string(it->type);
    if (g_strcmp0(prop, "Created") == 0) return g_variant_new_uint64(it->created);
    if (g_strcmp0(prop, "Modified") == 0) return g_variant_new_uint64(it->modified);
    g_set_error(err, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_PROPERTY, "unknown property");
    return NULL;
}

static gboolean on_item_set_prop(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *prop, GVariant *val, GError **err, gpointer ud) {
    (void)conn; (void)sender; (void)iface;
    KrDaemon *d = (KrDaemon *)ud;
    KrCollection *col = NULL;
    KrItem *it = kr_store_item_by_path(d->store, path, &col);
    if (!it || !col) {
        g_set_error(err, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_OBJECT, "item does not exist");
        return FALSE;
    }
    if (g_strcmp0(prop, "Label") == 0 && g_variant_is_of_type(val, G_VARIANT_TYPE_STRING)) {
        kr_item_set_label(it, g_variant_get_string(val, NULL));
        save_or_warn(d);
        emit_props_changed(d, it->path, "org.freedesktop.Secret.Item", "Label", g_variant_new_string(it->label));
        emit_col_signal(d, col, "ItemChanged", it->path);
        return TRUE;
    }
    if (g_strcmp0(prop, "Type") == 0 && g_variant_is_of_type(val, G_VARIANT_TYPE_STRING)) {
        kr_item_set_type(it, g_variant_get_string(val, NULL));
        save_or_warn(d);
        emit_props_changed(d, it->path, "org.freedesktop.Secret.Item", "Type", g_variant_new_string(it->type));
        emit_col_signal(d, col, "ItemChanged", it->path);
        return TRUE;
    }
    if (g_strcmp0(prop, "Attributes") == 0 && g_variant_is_of_type(val, G_VARIANT_TYPE("a{ss}"))) {
        GHashTable *ht = attrs_from_var(val);
        kr_item_set_attrs(it, ht);
        g_hash_table_unref(ht);
        save_or_warn(d);
        emit_props_changed(d, it->path, "org.freedesktop.Secret.Item", "Attributes", attrs_to_var(it->attrs));
        emit_col_signal(d, col, "ItemChanged", it->path);
        return TRUE;
    }
    g_set_error(err, G_DBUS_ERROR, G_DBUS_ERROR_INVALID_ARGS, "invalid property or type");
    return FALSE;
}

static const GDBusInterfaceVTable item_vtable = {
    .method_call = on_item_call,
    .get_property = on_item_get_prop,
    .set_property = on_item_set_prop,
};

static void register_item(KrDaemon *d, KrItem *it) {
    if (it->reg_id) return;
    it->reg_id = g_dbus_connection_register_object(
        d->conn, it->path, d->iface_item, &item_vtable, d, NULL, NULL);
}

/* ---- Collection interface ---- */

static void on_collection_call(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *method, GVariant *params,
    GDBusMethodInvocation *inv, gpointer ud) {
    (void)conn; (void)iface;
    KrDaemon *d = (KrDaemon *)ud;
    KrCollection *col = kr_store_col_by_path(d->store, path);
    if (!col) {
        g_dbus_method_invocation_return_dbus_error(
            inv, "org.freedesktop.Secret.Error.NoSuchObject", "collection does not exist");
        return;
    }

    if (g_strcmp0(method, "SearchItems") == 0) {
        GVariant *av = NULL;
        g_variant_get(params, "(@a{ss})", &av);
        GHashTable *q = attrs_from_var(av);
        g_variant_unref(av);

        GVariantBuilder res;
        g_variant_builder_init(&res, G_VARIANT_TYPE("ao"));
        for (guint i = 0; i < col->items->len; i++) {
            KrItem *it = g_ptr_array_index(col->items, i);
            if (kr_attrs_match(it->attrs, q)) {
                g_variant_builder_add(&res, "o", it->path);
            }
        }
        g_hash_table_unref(q);
        g_dbus_method_invocation_return_value(inv, g_variant_new("(ao)", &res));
        return;
    }

    if (g_strcmp0(method, "CreateItem") == 0) {
        GVariant *props_v = NULL;
        GVariant *sec_v = NULL;
        gboolean replace = FALSE;
        g_variant_get(params, "(@a{sv}@(oayays)b)", &props_v, &sec_v, &replace);

        guint8 *pt = NULL;
        gsize pt_len = 0;
        char *ctype = NULL;
        const char *en = NULL, *em = NULL;
        if (!decode_secret(d, sender, sec_v, &pt, &pt_len, &ctype, &en, &em)) {
            g_variant_unref(props_v);
            g_variant_unref(sec_v);
            g_dbus_method_invocation_return_dbus_error(inv, en, em);
            return;
        }
        g_variant_unref(sec_v);

        char *label = NULL;
        char *type = NULL;
        GHashTable *attrs = NULL;
        GVariantIter piter;
        const char *pk = NULL;
        GVariant *pv = NULL;
        g_variant_iter_init(&piter, props_v);
        while (g_variant_iter_next(&piter, "{&sv}", &pk, &pv)) {
            if (g_strcmp0(pk, "org.freedesktop.Secret.Item.Label") == 0 &&
                g_variant_is_of_type(pv, G_VARIANT_TYPE_STRING)) {
                g_free(label);
                label = g_strdup(g_variant_get_string(pv, NULL));
            } else if (g_strcmp0(pk, "org.freedesktop.Secret.Item.Type") == 0 &&
                       g_variant_is_of_type(pv, G_VARIANT_TYPE_STRING)) {
                g_free(type);
                type = g_strdup(g_variant_get_string(pv, NULL));
            } else if (g_strcmp0(pk, "org.freedesktop.Secret.Item.Attributes") == 0 &&
                       g_variant_is_of_type(pv, G_VARIANT_TYPE("a{ss}"))) {
                if (attrs) g_hash_table_unref(attrs);
                attrs = attrs_from_var(pv);
            }
            g_variant_unref(pv);
        }
        g_variant_unref(props_v);

        if (!attrs) attrs = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, g_free);
        gboolean replaced = FALSE;
        KrItem *it = kr_store_put_item(
            d->store, col, label, type, attrs, pt, pt_len, ctype, replace, &replaced);

        kr_wipe(pt, pt_len);
        g_free(pt);
        g_free(ctype);
        g_free(label);
        g_free(type);
        g_hash_table_unref(attrs);

        if (!replaced) register_item(d, it);
        save_or_warn(d);
        emit_col_signal(d, col, replaced ? "ItemChanged" : "ItemCreated", it->path);
        if (!replaced) emit_col_items_changed(d, col);
        g_dbus_method_invocation_return_value(inv, g_variant_new("(oo)", it->path, "/"));
        return;
    }

    if (g_strcmp0(method, "Delete") == 0) {
        char *col_path = g_strdup(col->path);
        for (guint i = 0; i < col->items->len; i++) {
            KrItem *it = g_ptr_array_index(col->items, i);
            if (it->reg_id) {
                g_dbus_connection_unregister_object(d->conn, it->reg_id);
                it->reg_id = 0;
            }
        }
        for (guint i = 0; i < d->store->aliases->len; i++) {
            KrAlias *a = g_ptr_array_index(d->store->aliases, i);
            if (g_strcmp0(a->col_id, col->id) == 0 && a->reg_id) {
                g_dbus_connection_unregister_object(d->conn, a->reg_id);
                a->reg_id = 0;
            }
        }
        if (col->reg_id) {
            g_dbus_connection_unregister_object(d->conn, col->reg_id);
            col->reg_id = 0;
        }
        kr_store_del_col(d->store, col);
        save_or_warn(d);
        g_dbus_connection_emit_signal(
            d->conn, NULL, KR_PATH_ROOT,
            "org.freedesktop.Secret.Service", "CollectionDeleted",
            g_variant_new("(o)", col_path), NULL);
        emit_props_changed(
            d, KR_PATH_ROOT, "org.freedesktop.Secret.Service",
            "Collections", service_cols_var(d->store));
        g_free(col_path);
        g_dbus_method_invocation_return_value(inv, g_variant_new("(o)", "/"));
        return;
    }

    g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.UnknownMethod", "unknown method");
}

static GVariant *on_collection_get_prop(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *prop, GError **err, gpointer ud) {
    (void)conn; (void)sender; (void)iface;
    KrDaemon *d = (KrDaemon *)ud;
    KrCollection *c = kr_store_col_by_path(d->store, path);
    if (!c) {
        g_set_error(err, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_OBJECT, "collection does not exist");
        return NULL;
    }
    if (g_strcmp0(prop, "Items") == 0) return col_items_var(c);
    if (g_strcmp0(prop, "Label") == 0) return g_variant_new_string(c->label);
    if (g_strcmp0(prop, "Locked") == 0) return g_variant_new_boolean(FALSE);
    if (g_strcmp0(prop, "Created") == 0) return g_variant_new_uint64(c->created);
    if (g_strcmp0(prop, "Modified") == 0) return g_variant_new_uint64(c->modified);
    g_set_error(err, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_PROPERTY, "unknown property");
    return NULL;
}

static gboolean on_collection_set_prop(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *prop, GVariant *val, GError **err, gpointer ud) {
    (void)conn; (void)sender; (void)iface;
    KrDaemon *d = (KrDaemon *)ud;
    KrCollection *c = kr_store_col_by_path(d->store, path);
    if (!c) {
        g_set_error(err, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_OBJECT, "collection does not exist");
        return FALSE;
    }
    if (g_strcmp0(prop, "Label") == 0 && g_variant_is_of_type(val, G_VARIANT_TYPE_STRING)) {
        g_free(c->label);
        c->label = g_strdup(g_variant_get_string(val, NULL));
        c->modified = (guint64)(g_get_real_time() / G_USEC_PER_SEC);
        save_or_warn(d);
        emit_props_changed(d, c->path, "org.freedesktop.Secret.Collection", "Label", g_variant_new_string(c->label));
        g_dbus_connection_emit_signal(
            d->conn, NULL, KR_PATH_ROOT,
            "org.freedesktop.Secret.Service", "CollectionChanged",
            g_variant_new("(o)", c->path), NULL);
        return TRUE;
    }
    g_set_error(err, G_DBUS_ERROR, G_DBUS_ERROR_INVALID_ARGS, "invalid property or type");
    return FALSE;
}

static const GDBusInterfaceVTable collection_vtable = {
    .method_call = on_collection_call,
    .get_property = on_collection_get_prop,
    .set_property = on_collection_set_prop,
};

static void register_collection(KrDaemon *d, KrCollection *c) {
    if (!c->reg_id) {
        c->reg_id = g_dbus_connection_register_object(
            d->conn, c->path, d->iface_collection, &collection_vtable, d, NULL, NULL);
    }
    for (guint i = 0; i < c->items->len; i++) {
        register_item(d, g_ptr_array_index(c->items, i));
    }
}

static void register_alias(KrDaemon *d, KrAlias *a) {
    if (!a->reg_id) {
        a->reg_id = g_dbus_connection_register_object(
            d->conn, a->path, d->iface_collection, &collection_vtable, d, NULL, NULL);
    }
}

/* ---- Service interface ---- */

static void on_service_call(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *method, GVariant *params,
    GDBusMethodInvocation *inv, gpointer ud) {
    (void)conn; (void)path; (void)iface;
    KrDaemon *d = (KrDaemon *)ud;

    if (g_strcmp0(method, "OpenSession") == 0) {
        const char *algo = NULL;
        GVariant *input = NULL;
        g_variant_get(params, "(&sv)", &algo, &input);

        KrSession *sess = g_new0(KrSession, 1);
        sess->id = d->next_sess_id++;
        sess->path = g_strdup_printf("%ss%" G_GUINT64_FORMAT, KR_PATH_SESS, sess->id);
        sess->sender = g_strdup(sender);

        GVariant *out_inner = NULL;
        if (g_strcmp0(algo, KR_ALGO_PLAIN) == 0) {
            sess->encrypted = FALSE;
            out_inner = g_variant_new_string("");
        } else if (g_strcmp0(algo, KR_ALGO_DH) == 0) {
            if (!g_variant_is_of_type(input, G_VARIANT_TYPE("ay"))) {
                g_variant_unref(input);
                session_free(sess);
                g_dbus_method_invocation_return_dbus_error(
                    inv, "org.freedesktop.DBus.Error.InvalidArgs", "DH input must be a byte array");
                return;
            }
            gsize plen = 0;
            const guint8 *pbytes = g_variant_get_fixed_array(input, &plen, 1);
            guint8 *our_pub = NULL;
            gsize our_pub_len = 0;
            if (!kr_dh_exchange(pbytes, plen, &our_pub, &our_pub_len, sess->aes_key)) {
                g_variant_unref(input);
                session_free(sess);
                g_dbus_method_invocation_return_dbus_error(
                    inv, "org.freedesktop.DBus.Error.InvalidArgs", "invalid DH public key");
                return;
            }
            sess->encrypted = TRUE;
            out_inner = bytes_to_var(our_pub, our_pub_len);
            g_free(our_pub);
        } else {
            g_variant_unref(input);
            session_free(sess);
            g_dbus_method_invocation_return_dbus_error(
                inv, "org.freedesktop.DBus.Error.NotSupported", "unsupported session algorithm");
            return;
        }
        g_variant_unref(input);

        sess->reg_id = g_dbus_connection_register_object(
            d->conn, sess->path, d->iface_session, &session_vtable, d, NULL, NULL);
        g_ptr_array_add(d->sessions, sess);
        g_dbus_method_invocation_return_value(inv, g_variant_new("(vo)", out_inner, sess->path));
        return;
    }

    if (g_strcmp0(method, "CreateCollection") == 0) {
        GVariant *props_v = NULL;
        const char *alias = NULL;
        g_variant_get(params, "(@a{sv}&s)", &props_v, &alias);

        if (alias && alias[0]) {
            KrAlias *ex = kr_store_alias(d->store, alias);
            if (ex) {
                KrCollection *c = kr_store_col_by_id(d->store, ex->col_id);
                if (c) {
                    g_variant_unref(props_v);
                    g_dbus_method_invocation_return_value(inv, g_variant_new("(oo)", c->path, "/"));
                    return;
                }
            }
        }

        char *label = NULL;
        GVariantIter piter;
        const char *pk = NULL;
        GVariant *pv = NULL;
        g_variant_iter_init(&piter, props_v);
        while (g_variant_iter_next(&piter, "{&sv}", &pk, &pv)) {
            if (g_strcmp0(pk, "org.freedesktop.Secret.Collection.Label") == 0 &&
                g_variant_is_of_type(pv, G_VARIANT_TYPE_STRING)) {
                g_free(label);
                label = g_strdup(g_variant_get_string(pv, NULL));
            }
            g_variant_unref(pv);
        }
        g_variant_unref(props_v);

        const char *hint = (alias && g_strcmp0(alias, "default") == 0) ? "login" : alias;
        KrCollection *c = kr_store_add_col(d->store, label, hint);
        g_free(label);
        register_collection(d, c);

        if (alias && alias[0]) {
            KrAlias *a = kr_store_set_alias(d->store, alias, c);
            if (a) register_alias(d, a);
        }
        save_or_warn(d);
        g_dbus_connection_emit_signal(
            d->conn, NULL, KR_PATH_ROOT,
            "org.freedesktop.Secret.Service", "CollectionCreated",
            g_variant_new("(o)", c->path), NULL);
        emit_props_changed(
            d, KR_PATH_ROOT, "org.freedesktop.Secret.Service",
            "Collections", service_cols_var(d->store));
        g_dbus_method_invocation_return_value(inv, g_variant_new("(oo)", c->path, "/"));
        return;
    }

    if (g_strcmp0(method, "SearchItems") == 0) {
        GVariant *av = NULL;
        g_variant_get(params, "(@a{ss})", &av);
        GHashTable *q = attrs_from_var(av);
        g_variant_unref(av);

        GVariantBuilder unlocked, locked;
        g_variant_builder_init(&unlocked, G_VARIANT_TYPE("ao"));
        g_variant_builder_init(&locked, G_VARIANT_TYPE("ao"));
        for (guint i = 0; i < d->store->collections->len; i++) {
            KrCollection *c = g_ptr_array_index(d->store->collections, i);
            for (guint j = 0; j < c->items->len; j++) {
                KrItem *it = g_ptr_array_index(c->items, j);
                if (kr_attrs_match(it->attrs, q)) {
                    g_variant_builder_add(&unlocked, "o", it->path);
                }
            }
        }
        g_hash_table_unref(q);
        g_dbus_method_invocation_return_value(inv, g_variant_new("(aoao)", &unlocked, &locked));
        return;
    }

    if (g_strcmp0(method, "Unlock") == 0) {
        GVariantIter *iter = NULL;
        g_variant_get(params, "(ao)", &iter);
        GVariantBuilder unlocked;
        g_variant_builder_init(&unlocked, G_VARIANT_TYPE("ao"));
        const char *obj = NULL;
        while (g_variant_iter_next(iter, "&o", &obj)) {
            if (kr_store_col_by_path(d->store, obj) || kr_store_item_by_path(d->store, obj, NULL)) {
                g_variant_builder_add(&unlocked, "o", obj);
            }
        }
        g_variant_iter_free(iter);
        g_dbus_method_invocation_return_value(inv, g_variant_new("(aoo)", &unlocked, "/"));
        return;
    }

    if (g_strcmp0(method, "Lock") == 0) {
        GVariantBuilder locked;
        g_variant_builder_init(&locked, G_VARIANT_TYPE("ao"));
        g_dbus_method_invocation_return_value(inv, g_variant_new("(aoo)", &locked, "/"));
        return;
    }

    if (g_strcmp0(method, "GetSecrets") == 0) {
        GVariantIter *iter = NULL;
        const char *sess_path = NULL;
        g_variant_get(params, "(ao&o)", &iter, &sess_path);
        KrSession *sess = find_session(d, sess_path, sender);
        if (!sess) {
            g_variant_iter_free(iter);
            g_dbus_method_invocation_return_dbus_error(
                inv, "org.freedesktop.Secret.Error.NoSession", "unknown or closed session");
            return;
        }
        GVariantBuilder map;
        g_variant_builder_init(&map, G_VARIANT_TYPE("a{o(oayays)}"));
        const char *obj = NULL;
        while (g_variant_iter_next(iter, "&o", &obj)) {
            KrItem *it = kr_store_item_by_path(d->store, obj, NULL);
            if (!it) continue;
            GVariant *sec = NULL;
            if (!encode_secret(sess, it, &sec)) {
                g_variant_builder_clear(&map);
                g_variant_iter_free(iter);
                g_dbus_method_invocation_return_dbus_error(
                    inv, "org.freedesktop.DBus.Error.Failed", "failed to encrypt secret");
                return;
            }
            g_variant_builder_add(&map, "{o@(oayays)}", it->path, sec);
        }
        g_variant_iter_free(iter);
        g_dbus_method_invocation_return_value(inv, g_variant_new("(a{o(oayays)})", &map));
        return;
    }

    if (g_strcmp0(method, "ReadAlias") == 0) {
        const char *name = NULL;
        g_variant_get(params, "(&s)", &name);
        KrAlias *a = kr_store_alias(d->store, name);
        KrCollection *c = a ? kr_store_col_by_id(d->store, a->col_id) : NULL;
        g_dbus_method_invocation_return_value(inv, g_variant_new("(o)", c ? c->path : "/"));
        return;
    }

    if (g_strcmp0(method, "SetAlias") == 0) {
        const char *name = NULL;
        const char *col_path = NULL;
        g_variant_get(params, "(&s&o)", &name, &col_path);
        if (!name[0]) {
            g_dbus_method_invocation_return_dbus_error(
                inv, "org.freedesktop.DBus.Error.InvalidArgs", "alias name is empty");
            return;
        }
        if (g_strcmp0(col_path, "/") == 0) {
            KrAlias *a = kr_store_alias(d->store, name);
            if (a && a->reg_id) {
                g_dbus_connection_unregister_object(d->conn, a->reg_id);
                a->reg_id = 0;
            }
            kr_store_del_alias(d->store, name);
            save_or_warn(d);
            g_dbus_method_invocation_return_value(inv, NULL);
            return;
        }
        KrCollection *c = kr_store_col_by_path(d->store, col_path);
        if (!c) {
            g_dbus_method_invocation_return_dbus_error(
                inv, "org.freedesktop.Secret.Error.NoSuchObject", "collection does not exist");
            return;
        }
        KrAlias *a = kr_store_set_alias(d->store, name, c);
        if (a) register_alias(d, a);
        save_or_warn(d);
        g_dbus_method_invocation_return_value(inv, NULL);
        return;
    }

    g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.UnknownMethod", "unknown method");
}

static GVariant *on_service_get_prop(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *prop, GError **err, gpointer ud) {
    (void)conn; (void)sender; (void)path; (void)iface;
    KrDaemon *d = (KrDaemon *)ud;
    if (g_strcmp0(prop, "Collections") == 0) {
        return service_cols_var(d->store);
    }
    g_set_error(err, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_PROPERTY, "unknown property");
    return NULL;
}

static const GDBusInterfaceVTable service_vtable = {
    .method_call = on_service_call,
    .get_property = on_service_get_prop,
};

/* ---- Lifecycle & bus signals ---- */

static void on_name_owner_changed(
    GDBusConnection *conn, const char *sender, const char *path,
    const char *iface, const char *sig, GVariant *params, gpointer ud) {
    (void)conn; (void)sender; (void)path; (void)iface; (void)sig;
    KrDaemon *d = (KrDaemon *)ud;
    const char *name = NULL, *old_owner = NULL, *new_owner = NULL;
    g_variant_get(params, "(&s&s&s)", &name, &old_owner, &new_owner);
    if (!old_owner[0] || new_owner[0]) return;
    for (guint i = d->sessions->len; i > 0; i--) {
        KrSession *s = g_ptr_array_index(d->sessions, i - 1);
        if (g_strcmp0(s->sender, old_owner) == 0) {
            unregister_session(d, s);
        }
    }
}

static void on_name_acquired(GDBusConnection *conn, const char *name, gpointer ud) {
    (void)conn;
    KrDaemon *d = (KrDaemon *)ud;
    d->acquired = TRUE;
    fprintf(stderr, "keyring: serving %s (file: %s)\n", name, d->store->file_path);
    fflush(stderr);
}

static void on_name_lost(GDBusConnection *conn, const char *name, gpointer ud) {
    (void)conn;
    KrDaemon *d = (KrDaemon *)ud;
    fprintf(stderr, "keyring: %s %s\n", d->acquired ? "lost" : "could not claim", name);
    fflush(stderr);
    d->exit_code = 1;
    g_main_loop_quit(d->loop);
}

static void on_bus_closed(GDBusConnection *conn, gboolean remote_peer_vanished, GError *err, gpointer ud) {
    (void)conn; (void)remote_peer_vanished;
    KrDaemon *d = (KrDaemon *)ud;
    fprintf(stderr, "keyring: bus closed%s%s\n", err ? ": " : "", err ? err->message : "");
    fflush(stderr);
    d->exit_code = 1;
    g_main_loop_quit(d->loop);
}

static gboolean on_term_signal(gpointer ud) {
    KrDaemon *d = (KrDaemon *)ud;
    fprintf(stderr, "keyring: stopping\n");
    fflush(stderr);
    g_main_loop_quit(d->loop);
    return G_SOURCE_REMOVE;
}

static GDBusConnection *connect_session_bus(GError **err) {
    for (int attempt = 0; attempt < 25; attempt++) {
        GError *e = NULL;
        GDBusConnection *c = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &e);
        if (c) return c;
        if (attempt == 24) {
            g_propagate_error(err, e);
            return NULL;
        }
        g_clear_error(&e);
        g_usleep(200000);
    }
    return NULL;
}

int kr_serve(const char *file_path, gboolean replace_name) {
    KrDaemon d;
    memset(&d, 0, sizeof(d));
    d.next_sess_id = 1;
    d.sessions = g_ptr_array_new_with_free_func(session_free);
    d.store = kr_store_new(file_path);

    GError *err = NULL;
    if (!kr_store_load(d.store, &err)) {
        fprintf(stderr, "keyring: load %s: %s\n", d.store->file_path, err->message);
        g_error_free(err);
        kr_store_free(d.store);
        g_ptr_array_unref(d.sessions);
        return 1;
    }
    kr_store_ensure_default(d.store);

    d.node_info = g_dbus_node_info_new_for_xml(INTROSPECTION_XML, &err);
    if (!d.node_info) {
        fprintf(stderr, "keyring: introspection xml: %s\n", err->message);
        g_error_free(err);
        kr_store_free(d.store);
        g_ptr_array_unref(d.sessions);
        return 1;
    }
    d.iface_service = g_dbus_node_info_lookup_interface(d.node_info, "org.freedesktop.Secret.Service");
    d.iface_collection = g_dbus_node_info_lookup_interface(d.node_info, "org.freedesktop.Secret.Collection");
    d.iface_item = g_dbus_node_info_lookup_interface(d.node_info, "org.freedesktop.Secret.Item");
    d.iface_session = g_dbus_node_info_lookup_interface(d.node_info, "org.freedesktop.Secret.Session");

    d.conn = connect_session_bus(&err);
    if (!d.conn) {
        fprintf(stderr, "keyring: session bus: %s\n", err ? err->message : "unavailable");
        g_clear_error(&err);
        g_dbus_node_info_unref(d.node_info);
        kr_store_free(d.store);
        g_ptr_array_unref(d.sessions);
        return 1;
    }
    g_dbus_connection_set_exit_on_close(d.conn, FALSE);
    g_signal_connect(d.conn, "closed", G_CALLBACK(on_bus_closed), &d);

    d.service_reg_id = g_dbus_connection_register_object(
        d.conn, KR_PATH_ROOT, d.iface_service, &service_vtable, &d, NULL, &err);
    if (!d.service_reg_id) {
        fprintf(stderr, "keyring: register service: %s\n", err ? err->message : "failed");
        g_clear_error(&err);
        g_object_unref(d.conn);
        g_dbus_node_info_unref(d.node_info);
        kr_store_free(d.store);
        g_ptr_array_unref(d.sessions);
        return 1;
    }

    for (guint i = 0; i < d.store->collections->len; i++) {
        register_collection(&d, g_ptr_array_index(d.store->collections, i));
    }
    for (guint i = 0; i < d.store->aliases->len; i++) {
        register_alias(&d, g_ptr_array_index(d.store->aliases, i));
    }

    d.noc_sub_id = g_dbus_connection_signal_subscribe(
        d.conn, "org.freedesktop.DBus", "org.freedesktop.DBus", "NameOwnerChanged",
        "/org/freedesktop/DBus", NULL, G_DBUS_SIGNAL_FLAGS_NONE,
        on_name_owner_changed, &d, NULL);

    GBusNameOwnerFlags flags = replace_name
        ? (G_BUS_NAME_OWNER_FLAGS_ALLOW_REPLACEMENT | G_BUS_NAME_OWNER_FLAGS_REPLACE)
        : G_BUS_NAME_OWNER_FLAGS_NONE;
    d.owner_id = g_bus_own_name_on_connection(
        d.conn, KR_BUS_NAME, flags, on_name_acquired, on_name_lost, &d, NULL);

    d.loop = g_main_loop_new(NULL, FALSE);
    g_unix_signal_add(SIGTERM, on_term_signal, &d);
    g_unix_signal_add(SIGINT, on_term_signal, &d);

    g_main_loop_run(d.loop);

    g_main_loop_unref(d.loop);
    if (d.owner_id) g_bus_unown_name(d.owner_id);
    if (d.noc_sub_id) g_dbus_connection_signal_unsubscribe(d.conn, d.noc_sub_id);
    while (d.sessions->len > 0) {
        unregister_session(&d, g_ptr_array_index(d.sessions, d.sessions->len - 1));
    }
    for (guint i = 0; i < d.store->aliases->len; i++) {
        KrAlias *a = g_ptr_array_index(d.store->aliases, i);
        if (a->reg_id) g_dbus_connection_unregister_object(d.conn, a->reg_id);
    }
    for (guint i = 0; i < d.store->collections->len; i++) {
        KrCollection *c = g_ptr_array_index(d.store->collections, i);
        for (guint j = 0; j < c->items->len; j++) {
            KrItem *it = g_ptr_array_index(c->items, j);
            if (it->reg_id) g_dbus_connection_unregister_object(d.conn, it->reg_id);
        }
        if (c->reg_id) g_dbus_connection_unregister_object(d.conn, c->reg_id);
    }
    if (d.service_reg_id) g_dbus_connection_unregister_object(d.conn, d.service_reg_id);
    g_object_unref(d.conn);
    g_dbus_node_info_unref(d.node_info);
    kr_store_free(d.store);
    g_ptr_array_unref(d.sessions);
    return d.exit_code;
}
