/* What TLS needs C of its own for. aws-lc calls back for three: a server's choice among the
 * protocols a client offers (ALPN), a server's choice of what it presents by the name a client
 * asks for (SNI), and a client's sessions, kept by a name for the next connection to resume.
 * All are a context's, freed with it. And what a connection gives as bytes of its own is copied
 * out here: the protocol agreed, the name asked for, the peer's certificate and its subject. */

#include "lock.h"

#include <string.h>

#include <openssl/bio.h>
#include <openssl/bytestring.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/mem.h>
#include <openssl/pool.h>
#include <openssl/ssl.h>
#include <openssl/x509.h>

/* How many names' sessions a context keeps at most, whatever it is asked. */
#define HELD_MOST 4096

struct held {
    char *host;
    SSL_SESSION *session;
};

/* What a server presents to a client that asks for `name`: a host's name, one with a first label
 * of `*` (any one label), or NULL for a client that asks for none of the others. */
struct identity {
    char *name;
    CRYPTO_BUFFER **certs;
    size_t certs_len;
    EVP_PKEY *key;
};

/* A context's: the protocols its server takes, most wanted first, as on the wire (each a length
 * byte and its name); what its server presents by name; and its client's sessions, `held_len`
 * names' at most, the oldest slot taken past that. */
struct settings {
    uint8_t *protocols;
    size_t protocols_len;
    struct identity *identities;
    size_t identities_len;
    struct held *held;
    size_t held_len;
    size_t next;
};

/* Guards the indexes below and every context's `held` and `identities`. */
MODDIL_LOCK(lock);
static int ctx_index = -1;
static int ssl_index = -1;

static void free_identity(struct identity *id) {
    for (size_t i = 0; i < id->certs_len; i++) {
        CRYPTO_BUFFER_free(id->certs[i]);
    }
    OPENSSL_free(id->certs);
    EVP_PKEY_free(id->key);
    OPENSSL_free(id->name);
    memset(id, 0, sizeof *id);
}

static void free_settings(void *parent, void *ptr, CRYPTO_EX_DATA *ad, int index, long argl,
                          void *argp) {
    (void)parent, (void)ad, (void)index, (void)argl, (void)argp;
    struct settings *s = ptr;
    if (s == NULL) {
        return;
    }
    for (size_t i = 0; i < s->held_len; i++) {
        OPENSSL_free(s->held[i].host);
        SSL_SESSION_free(s->held[i].session);
    }
    for (size_t i = 0; i < s->identities_len; i++) {
        free_identity(&s->identities[i]);
    }
    OPENSSL_free(s->held);
    OPENSSL_free(s->identities);
    OPENSSL_free(s->protocols);
    OPENSSL_free(s);
}

static void free_host(void *parent, void *ptr, CRYPTO_EX_DATA *ad, int index, long argl,
                      void *argp) {
    (void)parent, (void)ad, (void)index, (void)argl, (void)argp;
    OPENSSL_free(ptr);
}

/* `ctx`'s settings, made the first time; NULL if there is no memory for them. */
static struct settings *settings_of(SSL_CTX *ctx) {
    moddil_lock(&lock);
    if (ctx_index < 0) {
        ctx_index = SSL_CTX_get_ex_new_index(0, NULL, NULL, NULL, free_settings);
        ssl_index = SSL_get_ex_new_index(0, NULL, NULL, NULL, free_host);
    }
    struct settings *s = NULL;
    if (ctx_index >= 0 && ssl_index >= 0) {
        s = SSL_CTX_get_ex_data(ctx, ctx_index);
        if (s == NULL) {
            s = OPENSSL_zalloc(sizeof(struct settings));
            if (s != NULL && SSL_CTX_set_ex_data(ctx, ctx_index, s) != 1) {
                OPENSSL_free(s);
                s = NULL;
            }
        }
    }
    moddil_unlock(&lock);
    return s;
}

/* The server's choice: the first of its protocols the client offers too. A client that offers
 * none of them is refused (`no_application_protocol`); one that offers none at all is not
 * asked. */
static int choose(SSL *ssl, const uint8_t **out, uint8_t *out_len, const uint8_t *in,
                  unsigned in_len, void *arg) {
    (void)arg;
    const struct settings *s = SSL_CTX_get_ex_data(SSL_get_SSL_CTX(ssl), ctx_index);
    if (s == NULL) {
        return SSL_TLSEXT_ERR_NOACK;
    }
    for (size_t i = 0; i < s->protocols_len; i += 1 + s->protocols[i]) {
        for (unsigned j = 0; j < in_len; j += 1 + in[j]) {
            if (in[j] == s->protocols[i] && j + 1 + in[j] <= in_len &&
                memcmp(in + j + 1, s->protocols + i + 1, in[j]) == 0) {
                *out = in + j + 1;
                *out_len = in[j];
                return SSL_TLSEXT_ERR_OK;
            }
        }
    }
    return SSL_TLSEXT_ERR_ALERT_FATAL;
}

/* Has `ctx`'s server take the first of `protocols` (as on the wire, `len` bytes, well formed)
 * a client offers; whether it was set. */
int moddil_tls_server_protocols(SSL_CTX *ctx, const uint8_t *protocols, size_t len) {
    struct settings *s = settings_of(ctx);
    uint8_t *copy = OPENSSL_memdup(protocols, len);
    if (s == NULL || copy == NULL) {
        OPENSSL_free(copy);
        return 0;
    }
    OPENSSL_free(s->protocols);
    s->protocols = copy;
    s->protocols_len = len;
    SSL_CTX_set_alpn_select_cb(ctx, choose, NULL);
    return 1;
}

/* Keeps `session` in `s` under `host`, in place of the one held for it, or in the oldest slot.
 * Giving 1 keeps the reference passed. */
static int hold(struct settings *s, const char *host, SSL_SESSION *session) {
    char *name = OPENSSL_strdup(host);
    if (name == NULL) {
        return 0;
    }
    moddil_lock(&lock);
    if (s->held_len == 0) {
        moddil_unlock(&lock);
        OPENSSL_free(name);
        return 0;
    }
    size_t at = s->held_len;
    for (size_t i = 0; i < s->held_len; i++) {
        if (s->held[i].host != NULL && strcmp(s->held[i].host, host) == 0) {
            at = i;
        }
    }
    if (at == s->held_len) {
        at = s->next;
        s->next = (s->next + 1) % s->held_len;
    }
    struct held old = s->held[at];
    s->held[at].host = name;
    s->held[at].session = session;
    moddil_unlock(&lock);
    OPENSSL_free(old.host);
    SSL_SESSION_free(old.session);
    return 1;
}

/* A session a server gave: kept under the connection's name. Giving 1 keeps the reference
 * passed. */
static int keep(SSL *ssl, SSL_SESSION *session) {
    const char *host = SSL_get_ex_data(ssl, ssl_index);
    struct settings *s = SSL_CTX_get_ex_data(SSL_get_SSL_CTX(ssl), ctx_index);
    if (host == NULL || s == NULL) {
        return 0;
    }
    return hold(s, host, session);
}

/* The sessions `ctx`'s clients hold, written to `buf` if its `cap` holds them: their length, 0
 * if it holds none, -1 if they could not be written. Each is its name after that name's length
 * in two bytes, then the session as aws-lc writes one after its length in three. They are what
 * resumes a connection: as secret as a key. */
int64_t moddil_tls_sessions_save(SSL_CTX *ctx, uint8_t *buf, size_t cap) {
    struct settings *s = settings_of(ctx);
    CBB all;
    if (s == NULL || CBB_init(&all, 1024) != 1) {
        return -1;
    }
    int ok = 1;
    moddil_lock(&lock);
    for (size_t i = 0; ok && i < s->held_len; i++) {
        if (s->held[i].host == NULL || s->held[i].session == NULL) {
            continue;
        }
        uint8_t *der = NULL;
        size_t der_len = 0;
        CBB name, session;
        /* One that cannot be written (it is not resumable) is left out. */
        if (SSL_SESSION_to_bytes(s->held[i].session, &der, &der_len) != 1) {
            continue;
        }
        ok = CBB_add_u16_length_prefixed(&all, &name) == 1 &&
             CBB_add_bytes(&name, (const uint8_t *)s->held[i].host, strlen(s->held[i].host)) == 1 &&
             CBB_add_u24_length_prefixed(&all, &session) == 1 &&
             CBB_add_bytes(&session, der, der_len) == 1 && CBB_flush(&all) == 1;
        OPENSSL_cleanse(der, der_len);
        OPENSSL_free(der);
    }
    moddil_unlock(&lock);
    int64_t len = -1;
    if (ok) {
        len = (int64_t)CBB_len(&all);
        if (len > 0 && (size_t)len <= cap) {
            memcpy(buf, CBB_data(&all), (size_t)len);
        }
        OPENSSL_cleanse((void *)CBB_data(&all), CBB_len(&all));
    }
    CBB_cleanup(&all);
    return len;
}

/* Has `ctx`'s clients hold the sessions in the `len` bytes at `bytes`, which
 * `moddil_tls_sessions_save` wrote, each under its name: how many it holds of them, or -1 if
 * the bytes are not such. A session this aws-lc does not read (another version's) is left
 * out; one past its time is held, and not offered. */
int moddil_tls_sessions_load(SSL_CTX *ctx, const uint8_t *bytes, size_t len) {
    struct settings *s = settings_of(ctx);
    if (s == NULL) {
        return -1;
    }
    CBS all;
    CBS_init(&all, bytes, len);
    int held = 0;
    while (CBS_len(&all) > 0) {
        CBS name, der;
        if (CBS_get_u16_length_prefixed(&all, &name) != 1 ||
            CBS_get_u24_length_prefixed(&all, &der) != 1 || CBS_contains_zero_byte(&name)) {
            return -1;
        }
        char *host = OPENSSL_strndup((const char *)CBS_data(&name), CBS_len(&name));
        SSL_SESSION *session = SSL_SESSION_from_bytes(CBS_data(&der), CBS_len(&der), ctx);
        if (host != NULL && session != NULL && hold(s, host, session)) {
            held++;
        } else {
            SSL_SESSION_free(session);
            ERR_clear_error();
        }
        OPENSSL_free(host);
    }
    return held;
}

/* Has `ctx`'s clients keep the sessions servers give them, `most` names' at most (`HELD_MOST`
 * if more; none if 0, and those it held are let go); whether it was set. */
int moddil_tls_client_sessions(SSL_CTX *ctx, size_t most) {
    struct settings *s = settings_of(ctx);
    if (s == NULL) {
        return 0;
    }
    if (most > HELD_MOST) {
        most = HELD_MOST;
    }
    struct held *room = NULL;
    if (most > 0) {
        room = OPENSSL_calloc(most, sizeof(struct held));
        if (room == NULL) {
            return 0;
        }
    }
    moddil_lock(&lock);
    struct held *old = s->held;
    size_t old_len = s->held_len;
    s->held = room;
    s->held_len = most;
    s->next = 0;
    moddil_unlock(&lock);
    for (size_t i = 0; i < old_len; i++) {
        OPENSSL_free(old[i].host);
        SSL_SESSION_free(old[i].session);
    }
    OPENSSL_free(old);
    SSL_CTX_set_session_cache_mode(ctx, SSL_SESS_CACHE_CLIENT | SSL_SESS_CACHE_NO_INTERNAL);
    SSL_CTX_sess_set_new_cb(ctx, keep);
    return 1;
}

/* Whether `asked`, a host's name, is `name` or, if `name`'s first label is `*`, is it with any
 * one label there. Letters' case is not told apart. */
static int names(const char *name, const char *asked) {
    if (name[0] == '*' && name[1] == '.') {
        const char *dot = strchr(asked, '.');
        return dot != NULL && dot != asked && OPENSSL_strcasecmp(dot, name + 1) == 0;
    }
    return OPENSSL_strcasecmp(name, asked) == 0;
}

/* What a server presents, chosen as the handshake needs it: the identity for the name the client
 * asks for (one named whole before one with `*`), else the one for any other name, else the
 * context's own. */
static int present(SSL *ssl, void *arg) {
    (void)arg;
    struct settings *s = SSL_CTX_get_ex_data(SSL_get_SSL_CTX(ssl), ctx_index);
    if (s == NULL) {
        return 1;
    }
    const char *asked = SSL_get_servername(ssl, TLSEXT_NAMETYPE_host_name);
    CRYPTO_BUFFER **certs = NULL;
    size_t n = 0;
    EVP_PKEY *key = NULL;
    int ok = 1;
    moddil_lock(&lock);
    const struct identity *best = NULL;
    int rank = 0;
    for (size_t i = 0; i < s->identities_len; i++) {
        const struct identity *id = &s->identities[i];
        int r = id->name == NULL ? 1
                : asked == NULL || !names(id->name, asked) ? 0
                : id->name[0] == '*' ? 2
                : 3;
        if (r > rank) {
            rank = r;
            best = id;
        }
    }
    if (best != NULL) {
        certs = OPENSSL_calloc(best->certs_len, sizeof(CRYPTO_BUFFER *));
        if (certs == NULL) {
            ok = 0;
        } else {
            n = best->certs_len;
            for (size_t i = 0; i < n; i++) {
                CRYPTO_BUFFER_up_ref(best->certs[i]);
                certs[i] = best->certs[i];
            }
            EVP_PKEY_up_ref(best->key);
            key = best->key;
        }
    }
    moddil_unlock(&lock);
    if (key != NULL) {
        ok = SSL_set_chain_and_key(ssl, certs, n, key, NULL);
    }
    for (size_t i = 0; i < n; i++) {
        CRYPTO_BUFFER_free(certs[i]);
    }
    OPENSSL_free(certs);
    EVP_PKEY_free(key);
    return ok;
}

/* Has `ctx`'s server present, to a client that asks for `name` (NULL: for any name no other
 * identity is for), the certificates in the `len` bytes at `chain` (each DER after its length
 * in three bytes, the server's own first) with the private key PKCS #8 `key` holds, in place of
 * what it presented for that name; connections under way keep what they were given. 1 if set,
 * 0 if the chain or the key does not parse or there is no memory, -1 if the key is not the
 * first certificate's. */
int moddil_tls_server_identity(SSL_CTX *ctx, const char *name, const uint8_t *chain, size_t len,
                               const uint8_t *key, size_t key_len) {
    struct settings *s = settings_of(ctx);
    if (s == NULL) {
        return 0;
    }
    struct identity id = {0};
    int ok = 1;
    CBS all, pkcs8;
    CBS_init(&all, chain, len);
    size_t count = 0;
    for (CBS rest = all, one; CBS_len(&rest) > 0; count++) {
        if (!CBS_get_u24_length_prefixed(&rest, &one)) {
            return 0;
        }
    }
    if (count == 0) {
        return 0;
    }
    id.certs = OPENSSL_calloc(count, sizeof(CRYPTO_BUFFER *));
    if (id.certs == NULL) {
        return 0;
    }
    for (CBS one; ok && id.certs_len < count; id.certs_len++) {
        CBS_get_u24_length_prefixed(&all, &one);
        id.certs[id.certs_len] = CRYPTO_BUFFER_new_from_CBS(&one, NULL);
        if (id.certs[id.certs_len] == NULL) {
            ok = 0;
            break;
        }
    }
    CBS_init(&pkcs8, key, key_len);
    id.key = ok ? EVP_parse_private_key(&pkcs8) : NULL;
    if (id.key == NULL || (name != NULL && (id.name = OPENSSL_strdup(name)) == NULL)) {
        ok = 0;
    }
    /* Whether aws-lc takes the two together is asked of a context made for the question. */
    if (ok) {
        SSL_CTX *probe = SSL_CTX_new(TLS_method());
        if (probe == NULL) {
            ok = 0;
        } else if (SSL_CTX_set_chain_and_key(probe, id.certs, id.certs_len, id.key, NULL) != 1) {
            ok = -1;
        }
        SSL_CTX_free(probe);
    }
    if (ok != 1) {
        free_identity(&id);
        return ok;
    }
    struct identity old = {0};
    moddil_lock(&lock);
    size_t at = s->identities_len;
    for (size_t i = 0; i < s->identities_len; i++) {
        const char *have = s->identities[i].name;
        if (have == NULL || name == NULL ? have == name : OPENSSL_strcasecmp(have, name) == 0) {
            at = i;
        }
    }
    if (at == s->identities_len) {
        struct identity *more =
            OPENSSL_realloc(s->identities, (s->identities_len + 1) * sizeof(struct identity));
        if (more == NULL) {
            ok = 0;
        } else {
            s->identities = more;
            s->identities[s->identities_len++] = id;
        }
    } else {
        old = s->identities[at];
        s->identities[at] = id;
    }
    moddil_unlock(&lock);
    if (ok != 1) {
        free_identity(&id);
        return ok;
    }
    free_identity(&old);
    SSL_CTX_set_cert_cb(ctx, present, NULL);
    return 1;
}

/* Names the client connection `ssl`: `host` is what its sessions are kept under. The server is
 * offered the session held for it, if any: 1 if one was offered, 0 if none, -1 if the name
 * could not be noted. A session good for one use (TLS 1.3's) is held no longer. */
int moddil_tls_resume(SSL *ssl, const char *host) {
    struct settings *s = settings_of(SSL_get_SSL_CTX(ssl));
    char *name = OPENSSL_strdup(host);
    if (s == NULL || name == NULL || SSL_set_ex_data(ssl, ssl_index, name) != 1) {
        OPENSSL_free(name);
        return -1;
    }
    SSL_SESSION *session = NULL;
    moddil_lock(&lock);
    for (size_t i = 0; i < s->held_len; i++) {
        if (s->held[i].host != NULL && strcmp(s->held[i].host, host) == 0) {
            session = s->held[i].session;
            if (SSL_SESSION_should_be_single_use(session)) {
                OPENSSL_free(s->held[i].host);
                s->held[i].host = NULL;
                s->held[i].session = NULL;
            } else {
                SSL_SESSION_up_ref(session);
            }
            break;
        }
    }
    moddil_unlock(&lock);
    if (session == NULL) {
        return 0;
    }
    int offered = SSL_set_session(ssl, session) == 1;
    SSL_SESSION_free(session);
    return offered;
}

/* Copies `len` bytes at `from` to `buf` if its `cap` holds them; `len` either way. */
static int copied(const uint8_t *from, size_t len, uint8_t *buf, size_t cap) {
    if (len > 0 && len <= cap) {
        memcpy(buf, from, len);
    }
    return (int)len;
}

/* The protocol `ssl`'s handshake agreed (ALPN), copied to `buf` if its `cap` holds it: its
 * length, 0 if none was agreed. */
int moddil_tls_protocol(const SSL *ssl, uint8_t *buf, size_t cap) {
    const uint8_t *name = NULL;
    unsigned len = 0;
    SSL_get0_alpn_selected(ssl, &name, &len);
    return copied(name, len, buf, cap);
}

/* The name the client of `ssl` asked for (SNI), copied to `buf` if its `cap` holds it: its
 * length, 0 if it asked for none. */
int moddil_tls_server_name(const SSL *ssl, uint8_t *buf, size_t cap) {
    const char *name = SSL_get_servername(ssl, TLSEXT_NAMETYPE_host_name);
    return name == NULL ? 0 : copied((const uint8_t *)name, strlen(name), buf, cap);
}

/* The certificate `ssl`'s peer presented (its own, as DER), copied to `buf` if its `cap` holds
 * it: its length, 0 if it presented none. */
int moddil_tls_peer_certificate(const SSL *ssl, uint8_t *buf, size_t cap) {
    const STACK_OF(CRYPTO_BUFFER) *chain = SSL_get0_peer_certificates(ssl);
    if (chain == NULL || sk_CRYPTO_BUFFER_num(chain) == 0) {
        return 0;
    }
    const CRYPTO_BUFFER *own = sk_CRYPTO_BUFFER_value(chain, 0);
    return copied(CRYPTO_BUFFER_data(own), CRYPTO_BUFFER_len(own), buf, cap);
}

/* The subject of the certificate `ssl`'s peer presented, as RFC 2253 writes a name
 * (`CN=a client,O=Example`), copied to `buf` if its `cap` holds it: its length, 0 if the peer
 * presented no certificate. */
int moddil_tls_peer_subject(const SSL *ssl, uint8_t *buf, size_t cap) {
    X509 *x = SSL_get_peer_certificate(ssl);
    if (x == NULL) {
        return 0;
    }
    int n = 0;
    BIO *out = BIO_new(BIO_s_mem());
    if (out != NULL &&
        X509_NAME_print_ex(out, X509_get_subject_name(x), 0, XN_FLAG_RFC2253) >= 0) {
        const uint8_t *text = NULL;
        size_t len = 0;
        if (BIO_mem_contents(out, &text, &len) == 1) {
            n = copied(text, len, buf, cap);
        }
    }
    BIO_free(out);
    X509_free(x);
    return n;
}
