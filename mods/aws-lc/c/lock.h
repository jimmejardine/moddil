/* One lock for the shims' state that every thread shares: the OS's roots once read, and each
 * context's sessions. */

#ifndef MODDIL_AWS_LC_LOCK_H
#define MODDIL_AWS_LC_LOCK_H

#ifdef _WIN32
/* Without CryptoAPI's names, which are aws-lc's too (`X509_NAME`). */
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#define MODDIL_LOCK(name) static SRWLOCK name = SRWLOCK_INIT
#define moddil_lock(l) AcquireSRWLockExclusive(l)
#define moddil_unlock(l) ReleaseSRWLockExclusive(l)
#else
#include <pthread.h>
#define MODDIL_LOCK(name) static pthread_mutex_t name = PTHREAD_MUTEX_INITIALIZER
#define moddil_lock(l) pthread_mutex_lock(l)
#define moddil_unlock(l) pthread_mutex_unlock(l)
#endif

#endif
