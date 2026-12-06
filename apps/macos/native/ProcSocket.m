#import "AgentScreenPrivate.h"

#include <arpa/inet.h>
#include <libproc.h>
#include <stdlib.h>
#include <sys/proc_info.h>
#include <sys/socket.h>

static const int kMaxFdBufferBytes = 16 * 1024 * 1024;

bool SSPidListensOnTcpPort(int32_t pid, uint16_t port) {
    if (pid <= 0 || port == 0) {
        return false;
    }

    int needed = proc_pidinfo(pid, PROC_PIDLISTFDS, 0, NULL, 0);
    if (needed <= 0 || needed > kMaxFdBufferBytes) {
        return false;
    }

    int cap = needed;
    int headroom = (int)(sizeof(struct proc_fdinfo) * 64);
    if (cap <= kMaxFdBufferBytes - headroom) {
        cap += headroom;
    } else {
        cap = kMaxFdBufferBytes;
    }

    struct proc_fdinfo *fds = NULL;
    int actual = 0;
    for (int attempt = 0; attempt < 2; attempt++) {
        free(fds);
        fds = malloc((size_t)cap);
        if (fds == NULL) {
            return false;
        }
        actual = proc_pidinfo(pid, PROC_PIDLISTFDS, 0, fds, cap);
        if (actual <= 0) {
            free(fds);
            return false;
        }
        if (actual < cap || cap >= kMaxFdBufferBytes) {
            break;
        }
        cap = (cap <= kMaxFdBufferBytes / 2) ? (cap * 2) : kMaxFdBufferBytes;
    }

    bool found = false;
    int count = actual / (int)sizeof(struct proc_fdinfo);
    for (int i = 0; i < count; i++) {
        if (fds[i].proc_fdtype != PROX_FDTYPE_SOCKET) {
            continue;
        }
        struct socket_fdinfo sinfo;
        int sz = proc_pidfdinfo(
            pid,
            fds[i].proc_fd,
            PROC_PIDFDSOCKETINFO,
            &sinfo,
            (int)sizeof(sinfo)
        );
        if (sz != (int)sizeof(sinfo)) {
            continue;
        }
        if (sinfo.psi.soi_kind != SOCKINFO_TCP) {
            continue;
        }
        if (sinfo.psi.soi_family != AF_INET && sinfo.psi.soi_family != AF_INET6) {
            continue;
        }
        if (sinfo.psi.soi_proto.pri_tcp.tcpsi_state != TSI_S_LISTEN) {
            continue;
        }
        int lport = sinfo.psi.soi_proto.pri_tcp.tcpsi_ini.insi_lport;
        if (lport <= 0 || lport > UINT16_MAX) {
            continue;
        }
        if (ntohs((uint16_t)lport) == port) {
            found = true;
            break;
        }
    }

    free(fds);
    return found;
}
