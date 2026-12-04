#include "keyring.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void usage(FILE *out) {
    fprintf(out,
        "keyring %s — Freedesktop Secret Service (org.freedesktop.secrets) daemon and CLI\n"
        "\n"
        "Usage:\n"
        "  keyring serve [--file PATH] [--replace]\n"
        "  keyring ls  [--collection NAME|PATH]\n"
        "  keyring get [--collection NAME|PATH] [--dh] KEY=VAL...\n"
        "  keyring set [--collection NAME|PATH] [--label LABEL] [--dh] [--value VAL] KEY=VAL...\n"
        "  keyring rm  [--collection NAME|PATH] KEY=VAL...\n"
        "  keyring --version | --help\n",
        KR_VERSION);
}

static GVariant *bytes_to_var(const guint8 *data, gsize len) {
    GBytes *b = g_bytes_new(data ? data : (const guint8 *)"", len);
    GVariant *v = g_variant_new_from_bytes(G_VARIANT_TYPE("ay"), b, TRUE);
    g_bytes_unref(b);
    return v;
}

static char *resolve_col_path(const char *col) {
    if (!col || !col[0]) return g_strdup(KR_PATH_ALIAS "default");
    if (col[0] == '/') return g_strdup(col);
    return g_strconcat(KR_PATH_COL, col, NULL);
}

static gboolean parse_attrs(int argc, char **argv, int start, GHashTable **out) {
    GHashTable *ht = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, g_free);
    for (int i = start; i < argc; i++) {
        const char *eq = strchr(argv[i], '=');
        if (!eq || eq == argv[i]) {
            fprintf(stderr, "keyring: expected KEY=VAL, got %s\n", argv[i]);
            g_hash_table_unref(ht);
            return FALSE;
        }
        g_hash_table_insert(ht, g_strndup(argv[i], (gsize)(eq - argv[i])), g_strdup(eq + 1));
    }
    *out = ht;
    return TRUE;
}

static GVariant *attrs_to_var(GHashTable *ht) {
    GVariantBuilder b;
    g_variant_builder_init(&b, G_VARIANT_TYPE("a{ss}"));
    GHashTableIter it;
    gpointer k, v;
    g_hash_table_iter_init(&it, ht);
    while (g_hash_table_iter_next(&it, &k, &v)) {
        g_variant_builder_add(&b, "{ss}", (const char *)k, (const char *)v);
    }
    return g_variant_builder_end(&b);
}

static gboolean read_stdin_all(guint8 **buf_out, gsize *len_out) {
    GByteArray *arr = g_byte_array_new();
    guint8 tmp[4096];
    for (;;) {
        size_t n = fread(tmp, 1, sizeof(tmp), stdin);
        if (n > 0) g_byte_array_append(arr, tmp, (guint)n);
        if (n < sizeof(tmp)) {
            if (ferror(stdin)) {
                kr_wipe(arr->data, arr->len);
                g_byte_array_unref(arr);
                return FALSE;
            }
            break;
        }
    }
    kr_wipe(tmp, sizeof(tmp));
    *len_out = arr->len;
    *buf_out = g_byte_array_free(arr, FALSE);
    return TRUE;
}

static gboolean cli_open_session(
    GDBusConnection *conn, gboolean use_dh, char **path_out, guint8 aes_key[16]) {
    GError *err = NULL;
    void *priv = NULL;
    GVariant *in_inner = NULL;
    const char *algo = use_dh ? KR_ALGO_DH : KR_ALGO_PLAIN;

    if (use_dh) {
        guint8 *pub = NULL;
        gsize pub_len = 0;
        if (!kr_dh_generate(&pub, &pub_len, &priv)) {
            fprintf(stderr, "keyring: DH key generation failed\n");
            return FALSE;
        }
        in_inner = bytes_to_var(pub, pub_len);
        g_free(pub);
    } else {
        in_inner = g_variant_new_string("");
    }

    GVariant *res = g_dbus_connection_call_sync(
        conn, KR_BUS_NAME, KR_PATH_ROOT,
        "org.freedesktop.Secret.Service", "OpenSession",
        g_variant_new("(sv)", algo, in_inner),
        G_VARIANT_TYPE("(vo)"), G_DBUS_CALL_FLAGS_NONE, 10000, NULL, &err);
    if (!res) {
        fprintf(stderr, "keyring: OpenSession: %s\n", err->message);
        g_error_free(err);
        kr_dh_free_priv(priv);
        return FALSE;
    }

    GVariant *out_inner = NULL;
    char *spath = NULL;
    g_variant_get(res, "(vo)", &out_inner, &spath);
    g_variant_unref(res);

    gboolean ok = TRUE;
    if (use_dh) {
        if (!g_variant_is_of_type(out_inner, G_VARIANT_TYPE("ay"))) {
            fprintf(stderr, "keyring: unexpected DH response type\n");
            ok = FALSE;
        } else {
            gsize slen = 0;
            const guint8 *sbytes = g_variant_get_fixed_array(out_inner, &slen, 1);
            if (!kr_dh_derive(priv, sbytes, slen, aes_key)) {
                fprintf(stderr, "keyring: DH key derivation failed\n");
                ok = FALSE;
            }
        }
    }
    kr_dh_free_priv(priv);
    g_variant_unref(out_inner);
    if (!ok) {
        g_free(spath);
        return FALSE;
    }
    *path_out = spath;
    return TRUE;
}

static void cli_close_session(GDBusConnection *conn, const char *sess_path) {
    if (!conn || !sess_path) return;
    GVariant *r = g_dbus_connection_call_sync(
        conn, KR_BUS_NAME, sess_path,
        "org.freedesktop.Secret.Session", "Close",
        NULL, NULL, G_DBUS_CALL_FLAGS_NONE, 5000, NULL, NULL);
    if (r) g_variant_unref(r);
}

static int cmd_set(int argc, char **argv) {
    const char *col = NULL;
    const char *label = NULL;
    const char *val_arg = NULL;
    gboolean use_dh = FALSE;
    int i = 2;
    while (i < argc && argv[i][0] == '-') {
        if (strcmp(argv[i], "--collection") == 0 && i + 1 < argc) {
            col = argv[i + 1]; i += 2;
        } else if (strcmp(argv[i], "--label") == 0 && i + 1 < argc) {
            label = argv[i + 1]; i += 2;
        } else if (strcmp(argv[i], "--value") == 0 && i + 1 < argc) {
            val_arg = argv[i + 1]; i += 2;
        } else if (strcmp(argv[i], "--dh") == 0) {
            use_dh = TRUE; i++;
        } else if (strcmp(argv[i], "--") == 0) {
            i++; break;
        } else {
            fprintf(stderr, "keyring set: unknown option %s\n", argv[i]);
            return 2;
        }
    }
    if (i >= argc) {
        fprintf(stderr, "keyring set: need at least one KEY=VAL attribute\n");
        return 2;
    }
    GHashTable *attrs = NULL;
    if (!parse_attrs(argc, argv, i, &attrs)) return 2;

    guint8 *secret = NULL;
    gsize secret_len = 0;
    if (val_arg) {
        secret_len = strlen(val_arg);
        secret = g_memdup2(val_arg, secret_len + 1);
    } else if (!read_stdin_all(&secret, &secret_len)) {
        fprintf(stderr, "keyring set: failed reading stdin\n");
        g_hash_table_unref(attrs);
        return 1;
    }

    GError *err = NULL;
    GDBusConnection *conn = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &err);
    if (!conn) {
        fprintf(stderr, "keyring: session bus: %s\n", err->message);
        g_error_free(err);
        kr_wipe(secret, secret_len);
        g_free(secret);
        g_hash_table_unref(attrs);
        return 1;
    }

    char *sess_path = NULL;
    guint8 aes_key[16] = {0};
    int rc = 1;
    if (!cli_open_session(conn, use_dh, &sess_path, aes_key)) goto out;

    GVariant *param_v = NULL;
    GVariant *val_v = NULL;
    if (use_dh) {
        guint8 iv[16];
        guint8 *ct = NULL;
        gsize ct_len = 0;
        if (!kr_aes_encrypt(aes_key, secret, secret_len, iv, &ct, &ct_len)) {
            fprintf(stderr, "keyring set: encrypt failed\n");
            goto out;
        }
        param_v = bytes_to_var(iv, sizeof(iv));
        val_v = bytes_to_var(ct, ct_len);
        g_free(ct);
    } else {
        param_v = bytes_to_var(NULL, 0);
        val_v = bytes_to_var(secret, secret_len);
    }

    GVariantBuilder props;
    g_variant_builder_init(&props, G_VARIANT_TYPE("a{sv}"));
    g_variant_builder_add(&props, "{sv}", "org.freedesktop.Secret.Item.Label",
                          g_variant_new_string(label ? label : argv[i]));
    g_variant_builder_add(&props, "{sv}", "org.freedesktop.Secret.Item.Attributes",
                          attrs_to_var(attrs));

    char *col_path = resolve_col_path(col);
    GVariant *sec_v = g_variant_new("(o@ay@ays)", sess_path, param_v, val_v, "text/plain");
    GVariant *res = g_dbus_connection_call_sync(
        conn, KR_BUS_NAME, col_path,
        "org.freedesktop.Secret.Collection", "CreateItem",
        g_variant_new("(a{sv}@(oayays)b)", &props, sec_v, TRUE),
        G_VARIANT_TYPE("(oo)"), G_DBUS_CALL_FLAGS_NONE, 10000, NULL, &err);
    g_free(col_path);
    if (!res) {
        fprintf(stderr, "keyring set: CreateItem: %s\n", err->message);
        g_error_free(err);
        goto out;
    }
    g_variant_unref(res);
    rc = 0;

out:
    cli_close_session(conn, sess_path);
    kr_wipe(aes_key, sizeof(aes_key));
    g_free(sess_path);
    g_object_unref(conn);
    kr_wipe(secret, secret_len);
    g_free(secret);
    g_hash_table_unref(attrs);
    return rc;
}

static int cmd_get(int argc, char **argv) {
    const char *col = NULL;
    gboolean use_dh = FALSE;
    int i = 2;
    while (i < argc && argv[i][0] == '-') {
        if (strcmp(argv[i], "--collection") == 0 && i + 1 < argc) {
            col = argv[i + 1]; i += 2;
        } else if (strcmp(argv[i], "--dh") == 0) {
            use_dh = TRUE; i++;
        } else if (strcmp(argv[i], "--") == 0) {
            i++; break;
        } else {
            fprintf(stderr, "keyring get: unknown option %s\n", argv[i]);
            return 2;
        }
    }
    if (i >= argc) {
        fprintf(stderr, "keyring get: need at least one KEY=VAL attribute\n");
        return 2;
    }
    GHashTable *attrs = NULL;
    if (!parse_attrs(argc, argv, i, &attrs)) return 2;

    GError *err = NULL;
    GDBusConnection *conn = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &err);
    if (!conn) {
        fprintf(stderr, "keyring: session bus: %s\n", err->message);
        g_error_free(err);
        g_hash_table_unref(attrs);
        return 1;
    }

    char *col_path = resolve_col_path(col);
    GVariant *sres = g_dbus_connection_call_sync(
        conn, KR_BUS_NAME, col_path,
        "org.freedesktop.Secret.Collection", "SearchItems",
        g_variant_new("(@a{ss})", attrs_to_var(attrs)),
        G_VARIANT_TYPE("(ao)"), G_DBUS_CALL_FLAGS_NONE, 10000, NULL, &err);
    g_free(col_path);
    g_hash_table_unref(attrs);
    if (!sres) {
        fprintf(stderr, "keyring get: SearchItems: %s\n", err->message);
        g_error_free(err);
        g_object_unref(conn);
        return 1;
    }

    GVariantIter *iter = NULL;
    g_variant_get(sres, "(ao)", &iter);
    char *item_path = NULL;
    g_variant_iter_next(iter, "o", &item_path);
    g_variant_iter_free(iter);
    g_variant_unref(sres);

    if (!item_path) {
        g_object_unref(conn);
        return 1;
    }

    char *sess_path = NULL;
    guint8 aes_key[16] = {0};
    int rc = 1;
    if (!cli_open_session(conn, use_dh, &sess_path, aes_key)) goto out;

    GVariant *gres = g_dbus_connection_call_sync(
        conn, KR_BUS_NAME, item_path,
        "org.freedesktop.Secret.Item", "GetSecret",
        g_variant_new("(o)", sess_path),
        G_VARIANT_TYPE("((oayays))"), G_DBUS_CALL_FLAGS_NONE, 10000, NULL, &err);
    if (!gres) {
        fprintf(stderr, "keyring get: GetSecret: %s\n", err->message);
        g_error_free(err);
        goto out;
    }

    GVariant *sec_v = NULL;
    g_variant_get(gres, "(@(oayays))", &sec_v);
    g_variant_unref(gres);

    const char *rsp_sess = NULL, *ctype = NULL;
    GVariant *param_v = NULL, *val_v = NULL;
    g_variant_get(sec_v, "(&o@ay@ay&s)", &rsp_sess, &param_v, &val_v, &ctype);
    gsize plen = 0, vlen = 0;
    const guint8 *pbytes = g_variant_get_fixed_array(param_v, &plen, 1);
    const guint8 *vbytes = g_variant_get_fixed_array(val_v, &vlen, 1);

    if (use_dh) {
        guint8 *pt = NULL;
        gsize pt_len = 0;
        if (plen != 16 || !kr_aes_decrypt(aes_key, pbytes, vbytes, vlen, &pt, &pt_len)) {
            fprintf(stderr, "keyring get: decrypt failed\n");
        } else {
            if (pt_len > 0) (void)fwrite(pt, 1, pt_len, stdout);
            kr_wipe(pt, pt_len);
            g_free(pt);
            rc = 0;
        }
    } else {
        if (vlen > 0) (void)fwrite(vbytes, 1, vlen, stdout);
        rc = 0;
    }
    fflush(stdout);
    g_variant_unref(param_v);
    g_variant_unref(val_v);
    g_variant_unref(sec_v);

out:
    cli_close_session(conn, sess_path);
    kr_wipe(aes_key, sizeof(aes_key));
    g_free(sess_path);
    g_free(item_path);
    g_object_unref(conn);
    return rc;
}

static int cmd_rm(int argc, char **argv) {
    const char *col = NULL;
    int i = 2;
    while (i < argc && argv[i][0] == '-') {
        if (strcmp(argv[i], "--collection") == 0 && i + 1 < argc) {
            col = argv[i + 1]; i += 2;
        } else if (strcmp(argv[i], "--") == 0) {
            i++; break;
        } else {
            fprintf(stderr, "keyring rm: unknown option %s\n", argv[i]);
            return 2;
        }
    }
    if (i >= argc) {
        fprintf(stderr, "keyring rm: need at least one KEY=VAL attribute\n");
        return 2;
    }
    GHashTable *attrs = NULL;
    if (!parse_attrs(argc, argv, i, &attrs)) return 2;

    GError *err = NULL;
    GDBusConnection *conn = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &err);
    if (!conn) {
        fprintf(stderr, "keyring: session bus: %s\n", err->message);
        g_error_free(err);
        g_hash_table_unref(attrs);
        return 1;
    }

    char *col_path = resolve_col_path(col);
    GVariant *sres = g_dbus_connection_call_sync(
        conn, KR_BUS_NAME, col_path,
        "org.freedesktop.Secret.Collection", "SearchItems",
        g_variant_new("(@a{ss})", attrs_to_var(attrs)),
        G_VARIANT_TYPE("(ao)"), G_DBUS_CALL_FLAGS_NONE, 10000, NULL, &err);
    g_free(col_path);
    g_hash_table_unref(attrs);
    if (!sres) {
        fprintf(stderr, "keyring rm: SearchItems: %s\n", err->message);
        g_error_free(err);
        g_object_unref(conn);
        return 1;
    }

    GVariantIter *iter = NULL;
    g_variant_get(sres, "(ao)", &iter);
    const char *item_path = NULL;
    int rc = 0;
    while (g_variant_iter_next(iter, "&o", &item_path)) {
        GVariant *dres = g_dbus_connection_call_sync(
            conn, KR_BUS_NAME, item_path,
            "org.freedesktop.Secret.Item", "Delete",
            NULL, G_VARIANT_TYPE("(o)"), G_DBUS_CALL_FLAGS_NONE, 10000, NULL, &err);
        if (!dres) {
            fprintf(stderr, "keyring rm: Delete %s: %s\n", item_path, err->message);
            g_clear_error(&err);
            rc = 1;
        } else {
            g_variant_unref(dres);
        }
    }
    g_variant_iter_free(iter);
    g_variant_unref(sres);
    g_object_unref(conn);
    return rc;
}

static int cmd_ls(int argc, char **argv) {
    const char *col = NULL;
    int i = 2;
    while (i < argc && argv[i][0] == '-') {
        if (strcmp(argv[i], "--collection") == 0 && i + 1 < argc) {
            col = argv[i + 1]; i += 2;
        } else {
            fprintf(stderr, "keyring ls: unknown option %s\n", argv[i]);
            return 2;
        }
    }
    if (i < argc) {
        fprintf(stderr, "keyring ls: unexpected argument %s\n", argv[i]);
        return 2;
    }

    GError *err = NULL;
    GDBusConnection *conn = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &err);
    if (!conn) {
        fprintf(stderr, "keyring: session bus: %s\n", err->message);
        g_error_free(err);
        return 1;
    }

    GVariantBuilder empty;
    g_variant_builder_init(&empty, G_VARIANT_TYPE("a{ss}"));
    char *col_path = resolve_col_path(col);
    GVariant *sres = g_dbus_connection_call_sync(
        conn, KR_BUS_NAME, col_path,
        "org.freedesktop.Secret.Collection", "SearchItems",
        g_variant_new("(a{ss})", &empty),
        G_VARIANT_TYPE("(ao)"), G_DBUS_CALL_FLAGS_NONE, 10000, NULL, &err);
    g_free(col_path);
    if (!sres) {
        fprintf(stderr, "keyring ls: SearchItems: %s\n", err->message);
        g_error_free(err);
        g_object_unref(conn);
        return 1;
    }

    GVariantIter *iter = NULL;
    g_variant_get(sres, "(ao)", &iter);
    const char *item_path = NULL;
    while (g_variant_iter_next(iter, "&o", &item_path)) {
        GVariant *lres = g_dbus_connection_call_sync(
            conn, KR_BUS_NAME, item_path,
            "org.freedesktop.DBus.Properties", "Get",
            g_variant_new("(ss)", "org.freedesktop.Secret.Item", "Label"),
            G_VARIANT_TYPE("(v)"), G_DBUS_CALL_FLAGS_NONE, 5000, NULL, NULL);
        GVariant *ares = g_dbus_connection_call_sync(
            conn, KR_BUS_NAME, item_path,
            "org.freedesktop.DBus.Properties", "Get",
            g_variant_new("(ss)", "org.freedesktop.Secret.Item", "Attributes"),
            G_VARIANT_TYPE("(v)"), G_DBUS_CALL_FLAGS_NONE, 5000, NULL, NULL);

        const char *label = "";
        GVariant *lv = NULL;
        if (lres) {
            g_variant_get(lres, "(v)", &lv);
            if (g_variant_is_of_type(lv, G_VARIANT_TYPE_STRING)) {
                label = g_variant_get_string(lv, NULL);
            }
        }
        printf("%s\t%s", item_path, label);
        if (ares) {
            GVariant *av = NULL;
            g_variant_get(ares, "(v)", &av);
            if (g_variant_is_of_type(av, G_VARIANT_TYPE("a{ss}"))) {
                GVariantIter ait;
                const char *k = NULL, *v = NULL;
                gboolean first = TRUE;
                g_variant_iter_init(&ait, av);
                while (g_variant_iter_next(&ait, "{&s&s}", &k, &v)) {
                    printf("%s%s=%s", first ? "\t" : " ", k, v);
                    first = FALSE;
                }
            }
            if (av) g_variant_unref(av);
            g_variant_unref(ares);
        }
        printf("\n");
        if (lv) g_variant_unref(lv);
        if (lres) g_variant_unref(lres);
    }
    g_variant_iter_free(iter);
    g_variant_unref(sres);
    g_object_unref(conn);
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        usage(stderr);
        return 2;
    }
    if (strcmp(argv[1], "--help") == 0 || strcmp(argv[1], "-h") == 0) {
        usage(stdout);
        return 0;
    }
    if (strcmp(argv[1], "--version") == 0 || strcmp(argv[1], "-V") == 0) {
        printf("keyring %s\n", KR_VERSION);
        return 0;
    }
    if (strcmp(argv[1], "serve") == 0) {
        const char *file = NULL;
        gboolean replace = FALSE;
        for (int i = 2; i < argc; i++) {
            if (strcmp(argv[i], "--file") == 0 && i + 1 < argc) {
                file = argv[++i];
            } else if (strcmp(argv[i], "--replace") == 0) {
                replace = TRUE;
            } else {
                fprintf(stderr, "keyring serve: unknown option %s\n", argv[i]);
                return 2;
            }
        }
        return kr_serve(file, replace);
    }
    if (strcmp(argv[1], "set") == 0) return cmd_set(argc, argv);
    if (strcmp(argv[1], "get") == 0) return cmd_get(argc, argv);
    if (strcmp(argv[1], "rm") == 0) return cmd_rm(argc, argv);
    if (strcmp(argv[1], "ls") == 0) return cmd_ls(argc, argv);

    fprintf(stderr, "keyring: unknown command %s\n", argv[1]);
    usage(stderr);
    return 2;
}
