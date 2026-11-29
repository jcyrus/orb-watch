/* Reboot SM-R800 directly into Download (Wireless) mode over SSH. */
#include <linux/reboot.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>

int main(void)
{
    sync();
    if (syscall(__NR_reboot, LINUX_REBOOT_MAGIC1, LINUX_REBOOT_MAGIC2,
                LINUX_REBOOT_CMD_RESTART2, "wdownload") != 0) {
        perror("reboot(wdownload)");
        return 1;
    }
    return 0;
}
