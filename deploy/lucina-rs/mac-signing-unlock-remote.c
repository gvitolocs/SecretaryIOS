/*
 * mac-signing-unlock-remote.c: native macOS helper installed root:wheel 0755 at
 * /usr/local/bin/mac-signing-unlock-remote on MacAarhus.
 *
 * Compile on macOS:
 *   clang -O2 -Wall -Wextra -framework Security -framework CoreFoundation \
 *     -o /usr/local/bin/mac-signing-unlock-remote deploy/lucina-rs/mac-signing-unlock-remote.c
 *
 * 1. When invoked without --in-session, re-execs itself inside user/502's persistent
 *    launchd security session (`sudo -n /bin/launchctl asuser <uid> /usr/bin/sudo -n -u macos`)
 *    passing stdin untouched so the unlock persists across all subsequent SSH connections.
 * 2. Reads the dedicated signing keychain passphrase from stdin only into a stack buffer
 *    and immediately scrubs it with memset_s() after SecKeychainUnlock().
 * 3. Unlocks ONLY /Users/macos/Library/Keychains/ios-signing.keychain-db (never login.keychain-db),
 *    sets no idle timeout, keeps it first in the user search list, and optionally runs a real
 *    `codesign` smoke test on a temp copy in /tmp.
 */
#define __STDC_WANT_LIB_EXT1__ 1
#include <Security/Security.h>
#include <errno.h>
#include <limits.h>
#include <pwd.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define TARGET_USER "macos"
#define KEYCHAIN_NAME "ios-signing.keychain-db"
#define SELF_PATH "/usr/local/bin/mac-signing-unlock-remote"

static void scrub(void *buf, size_t len) {
#if defined(__APPLE__)
    (void)memset_s(buf, len, 0, len);
#else
    volatile unsigned char *p = (volatile unsigned char *)buf;
    while (len--) *p++ = 0;
#endif
}

static void json_escape(const char *src, char *dst, size_t dst_len) {
    size_t j = 0;
    for (size_t i = 0; src && src[i] && j + 2 < dst_len; i++) {
        unsigned char c = (unsigned char)src[i];
        if (c == '"' || c == '\\') {
            if (j + 2 >= dst_len) break;
            dst[j++] = '\\';
            dst[j++] = (char)c;
        } else if (c >= 0x20 && c < 0x7f) {
            dst[j++] = (char)c;
        } else {
            dst[j++] = ' ';
        }
    }
    dst[j] = '\0';
}

static void emit_json(bool ok, bool unlocked, bool verified, const char *identity,
                      const char *err, const char *why) {
    char host[128] = "MacAarhus";
    if (gethostname(host, sizeof(host) - 1) == 0) {
        host[sizeof(host) - 1] = '\0';
        char *dot = strchr(host, '.');
        if (dot) *dot = '\0';
    }
    char eh[128], ei[256], ee[64], ew[256];
    json_escape(host, eh, sizeof(eh));
    json_escape(identity ? identity : "", ei, sizeof(ei));
    json_escape(err ? err : "", ee, sizeof(ee));
    json_escape(why ? why : "", ew, sizeof(ew));

    if (ok) {
        printf("{\"host\":\"%s\",\"identity\":\"%s\",\"keychain\":\"%s\",\"ok\":true,\"unlocked\":%s,\"verified\":%s}\n",
               eh, ei, KEYCHAIN_NAME, unlocked ? "true" : "false", verified ? "true" : "false");
    } else {
        printf("{\"error\":\"%s\",\"host\":\"%s\",\"identity\":\"%s\",\"keychain\":\"%s\",\"ok\":false,\"unlocked\":%s,\"verified\":%s,\"why\":\"%s\"}\n",
               ee, eh, ei, KEYCHAIN_NAME, unlocked ? "true" : "false", verified ? "true" : "false", ew);
    }
    fflush(stdout);
}

static int run_cmd_capture(char *const argv[], char *out, size_t out_len) {
    int pipefd[2];
    if (pipe(pipefd) != 0) return -1;
    pid_t pid = fork();
    if (pid < 0) {
        close(pipefd[0]);
        close(pipefd[1]);
        return -1;
    }
    if (pid == 0) {
        close(pipefd[0]);
        dup2(pipefd[1], STDOUT_FILENO);
        dup2(pipefd[1], STDERR_FILENO);
        close(pipefd[1]);
        execv(argv[0], argv);
        _exit(127);
    }
    close(pipefd[1]);
    size_t total = 0;
    if (out && out_len > 1) {
        ssize_t n;
        while ((n = read(pipefd[0], out + total, out_len - 1 - total)) > 0) {
            total += (size_t)n;
            if (total + 1 >= out_len) break;
        }
        out[total] = '\0';
    } else {
        char sink[256];
        while (read(pipefd[0], sink, sizeof(sink)) > 0) {}
    }
    close(pipefd[0]);
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) return -1;
    return WIFEXITED(status) ? WEXITSTATUS(status) : 1;
}

static bool find_identity(const char *kc_path, char *sha1_out, size_t sha1_len,
                          char *name_out, size_t name_len) {
    char buf[4096] = {0};
    char *argv[] = {"/usr/bin/security", "find-identity", "-v", "-p", "codesigning",
                    (char *)kc_path, NULL};
    if (run_cmd_capture(argv, buf, sizeof(buf)) != 0) return false;
    char *line = buf;
    while (line && *line) {
        char *nl = strchr(line, '\n');
        if (nl) *nl = '\0';
        char *paren = strstr(line, ") ");
        if (paren) {
            char *p = paren + 2;
            size_t hex = 0;
            while (hex < 40 && ((p[hex] >= '0' && p[hex] <= '9') ||
                                (p[hex] >= 'A' && p[hex] <= 'F') ||
                                (p[hex] >= 'a' && p[hex] <= 'f'))) {
                hex++;
            }
            if (hex == 40 && p[40] == ' ' && p[41] == '"') {
                char *qend = strchr(p + 42, '"');
                if (qend && sha1_len > 40) {
                    memcpy(sha1_out, p, 40);
                    sha1_out[40] = '\0';
                    size_t nlen = (size_t)(qend - (p + 42));
                    if (nlen >= name_len) nlen = name_len - 1;
                    memcpy(name_out, p + 42, nlen);
                    name_out[nlen] = '\0';
                    return true;
                }
            }
        }
        line = nl ? nl + 1 : NULL;
    }
    return false;
}

static bool verify_codesign(const char *kc_path, const char *sha1, char *why, size_t why_len) {
    char dir_tmpl[] = "/tmp/mac-sign-verify.XXXXXX";
    char *dir = mkdtemp(dir_tmpl);
    if (!dir) {
        snprintf(why, why_len, "mkdtemp failed");
        return false;
    }
    char sample[PATH_MAX];
    snprintf(sample, sizeof(sample), "%s/sample", dir);

    char *cp_argv[] = {"/bin/cp", "/bin/echo", sample, NULL};
    if (run_cmd_capture(cp_argv, NULL, 0) != 0) {
        rmdir(dir);
        snprintf(why, why_len, "cp /bin/echo failed");
        return false;
    }
    chmod(sample, 0755);

    char out[512] = {0};
    char *cs_argv[] = {"/usr/bin/codesign", "--force", "--keychain", (char *)kc_path,
                       "-s", (char *)sha1, sample, NULL};
    int rc = run_cmd_capture(cs_argv, out, sizeof(out));
    unlink(sample);
    rmdir(dir);
    if (rc != 0) {
        snprintf(why, why_len, "%s", out[0] ? out : "codesign failed");
        return false;
    }
    return true;
}

int main(int argc, char **argv) {
    bool in_session = false;
    bool verify = true;
    bool status_only = false;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--in-session") == 0) {
            in_session = true;
        } else if (strcmp(argv[i], "--verify") == 0) {
            verify = true;
        } else if (strcmp(argv[i], "--no-verify") == 0) {
            verify = false;
        } else if (strcmp(argv[i], "--status") == 0) {
            status_only = true;
        } else {
            emit_json(false, false, false, "", "bad_args", "unexpected flag");
            return 2;
        }
    }

    struct passwd *pw = getpwnam(TARGET_USER);
    if (!pw) {
        emit_json(false, false, false, "", "no_user", "target user macos not found");
        return 1;
    }

    if (!in_session) {
        char uid_str[32];
        char home_env[PATH_MAX];
        snprintf(uid_str, sizeof(uid_str), "%u", (unsigned)pw->pw_uid);
        snprintf(home_env, sizeof(home_env), "HOME=%s", pw->pw_dir);
        const char *mode_flag = status_only ? "--status" : (verify ? "--verify" : "--no-verify");
        char *reexec_argv[] = {
            "/usr/bin/sudo", "-n",
            "/bin/launchctl", "asuser", uid_str,
            "/usr/bin/sudo", "-n", "-u", TARGET_USER,
            "/usr/bin/env", home_env, "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
            SELF_PATH, "--in-session", (char *)mode_flag,
            NULL
        };
        execv(reexec_argv[0], reexec_argv);
        emit_json(false, false, false, "", "session_exec_failed", "exec launchctl asuser failed");
        return 1;
    }

    char kc_path[PATH_MAX];
    char login_kc[PATH_MAX];
    snprintf(kc_path, sizeof(kc_path), "%s/Library/Keychains/%s", pw->pw_dir, KEYCHAIN_NAME);
    snprintf(login_kc, sizeof(login_kc), "%s/Library/Keychains/login.keychain-db", pw->pw_dir);

    struct stat st;
    if (stat(kc_path, &st) != 0) {
        emit_json(false, false, false, "", "missing_keychain",
                  "ios-signing.keychain-db does not exist yet; run setup-mac-signing-keychain.sh");
        return 1;
    }

    if (status_only) {
        char *info_argv[] = {"/usr/bin/security", "show-keychain-info", kc_path, NULL};
        bool unlocked = (run_cmd_capture(info_argv, NULL, 0) == 0);
        char sha1[64] = {0}, name[256] = {0};
        (void)find_identity(kc_path, sha1, sizeof(sha1), name, sizeof(name));
        emit_json(unlocked, unlocked, false, name, unlocked ? "" : "locked",
                  unlocked ? "" : "ios-signing.keychain-db is locked");
        return unlocked ? 0 : 1;
    }

    char secret[1024] = {0};
    if (!fgets(secret, sizeof(secret), stdin)) {
        emit_json(false, false, false, "", "no_value", "passphrase required on stdin");
        return 2;
    }
    size_t slen = strlen(secret);
    while (slen > 0 && (secret[slen - 1] == '\n' || secret[slen - 1] == '\r')) {
        secret[--slen] = '\0';
    }
    if (slen == 0) {
        scrub(secret, sizeof(secret));
        emit_json(false, false, false, "", "no_value", "passphrase required on stdin");
        return 2;
    }

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    SecKeychainRef kc_ref = NULL;
    OSStatus rc_open = SecKeychainOpen(kc_path, &kc_ref);
    if (rc_open != errSecSuccess || kc_ref == NULL) {
        scrub(secret, sizeof(secret));
        char why[128];
        snprintf(why, sizeof(why), "SecKeychainOpen failed (%d)", (int)rc_open);
        emit_json(false, false, false, "", "unlock_failed", why);
        return 1;
    }
    OSStatus rc_unlock = SecKeychainUnlock(kc_ref, (UInt32)slen, secret, true);
    scrub(secret, sizeof(secret));
    CFRelease(kc_ref);
#pragma clang diagnostic pop

    if (rc_unlock != errSecSuccess) {
        char why[128];
        snprintf(why, sizeof(why), "SecKeychainUnlock failed (%d)", (int)rc_unlock);
        emit_json(false, false, false, "", "unlock_failed", why);
        return 1;
    }

    /* Keep unlocked without idle timeout and ensure ios-signing.keychain-db stays first. */
    char *settings_argv[] = {"/usr/bin/security", "set-keychain-settings", kc_path, NULL};
    (void)run_cmd_capture(settings_argv, NULL, 0);

    if (stat(login_kc, &st) == 0) {
        char *list_argv[] = {"/usr/bin/security", "list-keychains", "-d", "user", "-s",
                             kc_path, login_kc, NULL};
        (void)run_cmd_capture(list_argv, NULL, 0);
    } else {
        char *list_argv[] = {"/usr/bin/security", "list-keychains", "-d", "user", "-s",
                             kc_path, NULL};
        (void)run_cmd_capture(list_argv, NULL, 0);
    }

    char sha1[64] = {0}, name[256] = {0};
    if (!find_identity(kc_path, sha1, sizeof(sha1), name, sizeof(name))) {
        emit_json(false, true, false, "", "no_identity",
                  "no valid codesigning identity in ios-signing.keychain-db");
        return 1;
    }

    bool verified = false;
    if (verify) {
        char why[256] = {0};
        verified = verify_codesign(kc_path, sha1, why, sizeof(why));
        if (!verified) {
            emit_json(false, true, false, name, "codesign_failed", why);
            return 1;
        }
    }

    emit_json(true, true, verified, name, "", "");
    return 0;
}
