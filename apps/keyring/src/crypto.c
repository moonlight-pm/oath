#include "keyring.h"

#include <limits.h>
#include <openssl/bn.h>
#include <openssl/core_names.h>
#include <openssl/crypto.h>
#include <openssl/evp.h>
#include <openssl/kdf.h>
#include <openssl/params.h>
#include <openssl/rand.h>

#define DH_PRIME_BYTES 128

void kr_wipe(void *buf, gsize len) {
    if (buf && len > 0) {
        OPENSSL_cleanse(buf, len);
    }
}

static gboolean hkdf_sha256_16(const guint8 *ikm, gsize ikm_len, guint8 out[16]) {
    EVP_KDF *kdf = EVP_KDF_fetch(NULL, "HKDF", NULL);
    if (!kdf) return FALSE;
    EVP_KDF_CTX *ctx = EVP_KDF_CTX_new(kdf);
    EVP_KDF_free(kdf);
    if (!ctx) return FALSE;

    char digest[] = "SHA256";
    unsigned char empty = 0;
    OSSL_PARAM params[5];
    size_t n = 0;
    params[n++] = OSSL_PARAM_construct_utf8_string(OSSL_KDF_PARAM_DIGEST, digest, 0);
    params[n++] = OSSL_PARAM_construct_octet_string(OSSL_KDF_PARAM_KEY, (void *)ikm, ikm_len);
    params[n++] = OSSL_PARAM_construct_octet_string(OSSL_KDF_PARAM_SALT, &empty, 0);
    params[n++] = OSSL_PARAM_construct_octet_string(OSSL_KDF_PARAM_INFO, &empty, 0);
    params[n++] = OSSL_PARAM_construct_end();

    gboolean ok = EVP_KDF_derive(ctx, out, 16, params) == 1;
    EVP_KDF_CTX_free(ctx);
    return ok;
}

gboolean kr_dh_generate(guint8 **pub_out, gsize *pub_len_out, void **priv_out) {
    gboolean ok = FALSE;
    BIGNUM *p = BN_get_rfc2409_prime_1024(NULL);
    BIGNUM *g = BN_new();
    BIGNUM *limit = BN_new();
    BIGNUM *priv = BN_secure_new();
    BIGNUM *pub = BN_new();
    BN_CTX *ctx = BN_CTX_new();
    if (!p || !g || !limit || !priv || !pub || !ctx) goto done;

    if (!BN_set_word(g, 2)) goto done;
    /* priv in [2, p - 2] */
    if (!BN_copy(limit, p) || !BN_sub_word(limit, 3)) goto done;
    if (!BN_priv_rand_range(priv, limit) || !BN_add_word(priv, 2)) goto done;
    BN_set_flags(priv, BN_FLG_CONSTTIME);

    if (!BN_mod_exp(pub, g, priv, p, ctx)) goto done;

    guint8 *buf = g_malloc(DH_PRIME_BYTES);
    if (BN_bn2binpad(pub, buf, DH_PRIME_BYTES) != DH_PRIME_BYTES) {
        g_free(buf);
        goto done;
    }

    *pub_out = buf;
    *pub_len_out = DH_PRIME_BYTES;
    *priv_out = priv;
    priv = NULL;
    ok = TRUE;

done:
    BN_free(p);
    BN_free(g);
    BN_free(limit);
    BN_clear_free(priv);
    BN_free(pub);
    BN_CTX_free(ctx);
    return ok;
}

void kr_dh_free_priv(void *priv) {
    BN_clear_free((BIGNUM *)priv);
}

gboolean kr_dh_derive(void *priv, const guint8 *peer_pub, gsize peer_len, guint8 key_out[16]) {
    if (!priv || !peer_pub || peer_len == 0 || peer_len > 256) return FALSE;
    while (peer_len > 0 && *peer_pub == 0) {
        peer_pub++;
        peer_len--;
    }
    if (peer_len == 0 || peer_len > DH_PRIME_BYTES) return FALSE;

    gboolean ok = FALSE;
    BIGNUM *p = BN_get_rfc2409_prime_1024(NULL);
    BIGNUM *p_minus_1 = BN_new();
    BIGNUM *peer = BN_bin2bn(peer_pub, (int)peer_len, NULL);
    BIGNUM *shared = BN_secure_new();
    BN_CTX *ctx = BN_CTX_new();
    guint8 ikm[DH_PRIME_BYTES];

    if (!p || !p_minus_1 || !peer || !shared || !ctx) goto done;
    if (!BN_copy(p_minus_1, p) || !BN_sub_word(p_minus_1, 1)) goto done;
    /* Reject trivial peer keys: require 1 < peer < p - 1. */
    if (BN_cmp(peer, BN_value_one()) <= 0 || BN_cmp(peer, p_minus_1) >= 0) goto done;

    BIGNUM *x = (BIGNUM *)priv;
    BN_set_flags(x, BN_FLG_CONSTTIME);
    if (!BN_mod_exp(shared, peer, x, p, ctx)) goto done;
    if (BN_bn2binpad(shared, ikm, DH_PRIME_BYTES) != DH_PRIME_BYTES) goto done;

    ok = hkdf_sha256_16(ikm, sizeof(ikm), key_out);

done:
    kr_wipe(ikm, sizeof(ikm));
    BN_free(p);
    BN_free(p_minus_1);
    BN_free(peer);
    BN_clear_free(shared);
    BN_CTX_free(ctx);
    return ok;
}

gboolean kr_dh_exchange(
    const guint8 *peer_pub, gsize peer_len,
    guint8 **our_pub_out, gsize *our_pub_len_out,
    guint8 key_out[16]) {
    void *priv = NULL;
    guint8 *pub = NULL;
    gsize pub_len = 0;

    if (!kr_dh_generate(&pub, &pub_len, &priv)) return FALSE;
    if (!kr_dh_derive(priv, peer_pub, peer_len, key_out)) {
        kr_dh_free_priv(priv);
        g_free(pub);
        return FALSE;
    }
    kr_dh_free_priv(priv);
    *our_pub_out = pub;
    *our_pub_len_out = pub_len;
    return TRUE;
}

gboolean kr_aes_encrypt(
    const guint8 key[16], const guint8 *pt, gsize pt_len,
    guint8 iv_out[16], guint8 **ct_out, gsize *ct_len_out) {
    if (pt_len > (gsize)(INT_MAX - 16)) return FALSE;
    if (RAND_bytes(iv_out, 16) != 1) return FALSE;

    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) return FALSE;

    guint8 *ct = g_malloc(pt_len + 16);
    int len1 = 0, len2 = 0;
    gboolean ok = FALSE;

    if (EVP_EncryptInit_ex(ctx, EVP_aes_128_cbc(), NULL, key, iv_out) != 1) goto done;
    if (pt_len > 0 && EVP_EncryptUpdate(ctx, ct, &len1, pt, (int)pt_len) != 1) goto done;
    if (EVP_EncryptFinal_ex(ctx, ct + len1, &len2) != 1) goto done;

    *ct_out = ct;
    *ct_len_out = (gsize)(len1 + len2);
    ct = NULL;
    ok = TRUE;

done:
    g_free(ct);
    EVP_CIPHER_CTX_free(ctx);
    return ok;
}

gboolean kr_aes_decrypt(
    const guint8 key[16], const guint8 iv[16], const guint8 *ct, gsize ct_len,
    guint8 **pt_out, gsize *pt_len_out) {
    if (ct_len == 0 || (ct_len % 16) != 0 || ct_len > (gsize)INT_MAX) return FALSE;

    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) return FALSE;

    guint8 *pt = g_malloc(ct_len + 1);
    int len1 = 0, len2 = 0;
    gboolean ok = FALSE;

    if (EVP_DecryptInit_ex(ctx, EVP_aes_128_cbc(), NULL, key, iv) != 1) goto done;
    if (EVP_DecryptUpdate(ctx, pt, &len1, ct, (int)ct_len) != 1) goto done;
    if (EVP_DecryptFinal_ex(ctx, pt + len1, &len2) != 1) goto done;

    gsize total = (gsize)(len1 + len2);
    pt[total] = 0;
    *pt_out = pt;
    *pt_len_out = total;
    pt = NULL;
    ok = TRUE;

done:
    if (pt) {
        kr_wipe(pt, ct_len + 1);
        g_free(pt);
    }
    EVP_CIPHER_CTX_free(ctx);
    return ok;
}
