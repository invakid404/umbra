#include <CoreFoundation/CoreFoundation.h>
#include <pwd.h>
#include <stdio.h>
#include <unistd.h>

int main(void) {
    int user_found = getpwuid(getuid()) != NULL;
    CFStringRef domain = CFSTR("dev.umbra.prefs-check");
    Boolean forced = CFPreferencesAppValueIsForced(CFSTR("umbra-missing-key"), domain);
    Boolean synced = CFPreferencesAppSynchronize(domain);
    printf("prefs: user lookup found %d\n", user_found);
    printf("prefs: missing key forced %d\n", forced);
    printf("prefs: sync answer %d\n", synced);
    fflush(stdout);
    return user_found && !forced && synced ? 0 : 1;
}
