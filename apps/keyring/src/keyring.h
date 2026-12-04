#ifndef KEYRING_H
#define KEYRING_H

#include <gio/gio.h>
#include <glib.h>
#include <stdint.h>

#define KR_VERSION "0.1.0"
#define KR_BUS_NAME "org.freedesktop.secrets"
#define KR_PATH_ROOT "/org/freedesktop/secrets"
#define KR_PATH_COL "/org/freedesktop/secrets/collection/"
#define KR_PATH_ALIAS "/org/freedesktop/secrets/aliases/"
#define KR_PATH_SESS "/org/freedesktop/secrets/session/"
#define KR_TYPE_GENERIC "org.freedesktop.Secret.Generic"
#define KR_ALGO_PLAIN "plain"
#define KR_ALGO_DH "dh-ietf1024-sha256-aes128-cbc-pkcs7"

typedef struct {
    guint64 id;
    char *col_id;
    char *path;
    char *label;
    char *type;
    char *content_type;
    guint8 *secret;
    gsize secret_len;
    GHashTable *attrs;
    guint64 created;
    guint64 modified;
    guint reg_id;
} KrItem;

typedef struct {
    char *id;
    char *path;
    char *label;
    guint64 created;
    guint64 modified;
    GPtrArray *items;
    guint reg_id;
} KrCollection;

typedef struct {
    char *name;
    char *path;
    char *col_id;
    guint reg_id;
} KrAlias;

typedef struct {
    char *file_path;
    guint64 next_id;
    GPtrArray *collections;
    GPtrArray *aliases;
} KrStore;

/* crypto.c */
void kr_wipe(void *buf, gsize len);
gboolean kr_dh_generate(guint8 **pub_out, gsize *pub_len_out, void **priv_out);
void kr_dh_free_priv(void *priv);
gboolean kr_dh_derive(void *priv, const guint8 *peer_pub, gsize peer_len, guint8 key_out[16]);
gboolean kr_dh_exchange(
    const guint8 *peer_pub, gsize peer_len,
    guint8 **our_pub_out, gsize *our_pub_len_out,
    guint8 key_out[16]);
gboolean kr_aes_encrypt(
    const guint8 key[16], const guint8 *pt, gsize pt_len,
    guint8 iv_out[16], guint8 **ct_out, gsize *ct_len_out);
gboolean kr_aes_decrypt(
    const guint8 key[16], const guint8 iv[16], const guint8 *ct, gsize ct_len,
    guint8 **pt_out, gsize *pt_len_out);

/* store.c */
char *kr_default_store_path(void);
char *kr_slug(const char *raw, const char *fallback);
gboolean kr_attrs_match(GHashTable *item_attrs, GHashTable *query);
gboolean kr_attrs_equal(GHashTable *a, GHashTable *b);

KrStore *kr_store_new(const char *file_path);
void kr_store_free(KrStore *s);
gboolean kr_store_load(KrStore *s, GError **err);
gboolean kr_store_save(KrStore *s, GError **err);
void kr_store_ensure_default(KrStore *s);

KrCollection *kr_store_col_by_id(KrStore *s, const char *id);
KrCollection *kr_store_col_by_path(KrStore *s, const char *path);
KrAlias *kr_store_alias(KrStore *s, const char *name);
KrItem *kr_store_item_by_path(KrStore *s, const char *path, KrCollection **col_out);

KrCollection *kr_store_add_col(KrStore *s, const char *label, const char *hint);
gboolean kr_store_del_col(KrStore *s, KrCollection *col);
KrAlias *kr_store_set_alias(KrStore *s, const char *name, KrCollection *col);
void kr_store_del_alias(KrStore *s, const char *name);

KrItem *kr_store_put_item(
    KrStore *s, KrCollection *col,
    const char *label, const char *type, GHashTable *attrs,
    const guint8 *secret, gsize secret_len, const char *content_type,
    gboolean replace, gboolean *replaced_out);
gboolean kr_store_del_item(KrCollection *col, KrItem *item);
void kr_item_set_secret(KrItem *it, const guint8 *secret, gsize len, const char *ctype);
void kr_item_set_attrs(KrItem *it, GHashTable *attrs);
void kr_item_set_label(KrItem *it, const char *label);
void kr_item_set_type(KrItem *it, const char *type);

/* daemon.c */
int kr_serve(const char *file_path, gboolean replace_name);

#endif
