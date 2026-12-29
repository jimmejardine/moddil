/* What TLS needs C of its own for. aws-lc calls back for two: a server's choice among the
 * protocols a client offers (ALPN), and a client's sessions, kept by host for the next
 * connection to resume. Both are a context's, freed with it. And what a connection gives as
 * bytes of its own is copied out here: the protocol agreed, the peer's certificate and its
 * subject. */

#include "lock.h"

#include <string.h>

#include <openssl/bio.h>
#include <openssl/mem.h>
#include <openssl/pool.h>
#include <openssl/ssl.h>
#include <openssl/x509.h>

/* How many hosts' sessions a context keeps: past it, the oldest slot is taken. */
#define HELD 64

struct held {
    char *host;
    SSL_SESSION *session;
};

/* A context's: the protocols its server takes, most wanted first, as on the wire (each a length
 * byte and its name); and its client's sessions. */
struct settings {
    uint8_t *protocols;
    size_t protocols_len;
    struct held held[HELD];
    size_t next;
};

/* Guards the indexes below and every context's `held`. */
MODDIL_LOCK(lock);
static int ctx_index = -1;
static int ssl_index = -1;

static void free_settings(void *parent, void *ptr, CRYPTO_EX_DATA *ad, int index, long argl,
                          void *argp) {
    (void)parent, (void)ad, (void)index, (void)argl, (void)argp;
    struct settings *s = ptr;
    if (s == NULL) {
        return;
    }
    for (size_t i = 0; i < HELD; i++) {
        OPENSSL_free(s->held[i].host);
        SSL_SESSION_free(s->held[i].session);
    }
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

/* A session a server gave: kept for the connection's host, in place of the one held for it, or
 * in the oldest slot. Giving 1 keeps the reference passed. */
static int keep(SSL *ssl, SSL_SESSION *session) {
    const char *host = SSL_get_ex_data(ssl, ssl_index);
    struct settings *s = SSL_CTX_get_ex_data(SSL_get_SSL_CTX(ssl), ctx_index);
    if (host == NULL || s == NULL) {
        return 0;
    }
    char *name = OPENSSL_strdup(host);
    if (name == NULL) {
        return 0;
    }
    moddil_lock(&lock);
    size_t at = HELD;
    for (size_t i = 0; i < HELD; i++) {
        if (s->held[i].host != NULL && strcmp(s->held[i].host, host) == 0) {
            at = i;
        }
    }
    if (at == HELD) {
        at = s->next;
        s->next = (s->next + 1) % HELD;
    }
    struct held old = s->held[at];
    s->held[at].host = name;
    s->held[at].session = session;
    moddil_unlock(&lock);
    OPENSSL_free(old.host);
    SSL_SESSION_free(old.session);
    return 1;
}

/* Has `ctx`'s clients keep the sessions servers give them; whether it was set. */
int moddil_tls_client_sessions(SSL_CTX *ctx) {
    if (settings_of(ctx) == NULL) {
        return 0;
    }
    SSL_CTX_set_session_cache_mode(ctx, SSL_SESS_CACHE_CLIENT | SSL_SESS_CACHE_NO_INTERNAL);
    SSL_CTX_sess_set_new_cb(ctx, keep);
    return 1;
}

/* Names the client connection `ssl`'s host, under which its sessions are kept, and offers the
 * server the session held for it, if any: 1 if one was offered, 0 if none, -1 if the host could
 * not be noted. A session good for one use (TLS 1.3's) is held no longer. */
int moddil_tls_resume(SSL *ssl, const char *host) {
    struct settings *s = settings_of(SSL_get_SSL_CTX(ssl));
    char *name = OPENSSL_strdup(host);
    if (s == NULL || name == NULL || SSL_set_ex_data(ssl, ssl_index, name) != 1) {
        OPENSSL_free(name);
        return -1;
    }
    SSL_SESSION *session = NULL;
    moddil_lock(&lock);
    for (size_t i = 0; i < HELD; i++) {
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
