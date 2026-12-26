// Companion to linux-desktop-smoke.sh. Run only in its disposable Xvfb and
// accessibility bus. Read names from the launched app, never from text fields.
// The only actions allowed here are five exact navigation buttons.
#include <atspi/atspi.h>
#include <stdio.h>

static AtspiAccessible *lookup(AtspiAccessible *node, const char *target,
                               gboolean button, int depth, int *budget) {
    if (depth > 32 || --*budget < 0)
        return NULL;
    gchar *name = atspi_accessible_get_name(node, NULL);
    gboolean match = g_strcmp0(name, target) == 0;
    g_free(name);
    if (match && (!button || atspi_accessible_get_role(node, NULL) == ATSPI_ROLE_PUSH_BUTTON))
        return g_object_ref(node);
    int children = atspi_accessible_get_child_count(node, NULL);
    for (int i = 0; i < children && *budget > 0; i++) {
        AtspiAccessible *child = atspi_accessible_get_child_at_index(node, i, NULL);
        if (!child)
            continue;
        AtspiAccessible *hit = lookup(child, target, button, depth + 1, budget);
        g_object_unref(child);
        if (hit)
            return hit;
    }
    return NULL;
}

static gboolean check(AtspiAccessible *desktop, guint pid, const char *target, gboolean click) {
    gint64 deadline = g_get_monotonic_time() + 12 * G_TIME_SPAN_SECOND;
    gboolean found_app = FALSE;
    while (g_get_monotonic_time() < deadline) {
        for (int i = 0; i < 32 && g_main_context_iteration(NULL, FALSE); i++) {}
        int count = atspi_accessible_get_child_count(desktop, NULL);
        for (int i = 0; i < count; i++) {
            AtspiAccessible *app = atspi_accessible_get_child_at_index(desktop, i, NULL);
            if (!app)
                continue;
            AtspiAccessible *hit = NULL;
            if (atspi_accessible_get_process_id(app, NULL) == pid) {
                found_app = TRUE;
                int budget = 1024;
                hit = lookup(app, target, click, 0, &budget);
            }
            g_object_unref(app);
            if (!hit)
                continue;
            gboolean ok = TRUE;
            if (click) {
                AtspiAction *action = atspi_accessible_get_action_iface(hit);
                ok = action && atspi_action_get_n_actions(action, NULL) > 0 &&
                     atspi_action_do_action(action, 0, NULL);
                g_clear_object(&action);
            }
            g_object_unref(hit);
            if (!ok)
                fprintf(stderr, "FAIL: navigation button could not be activated: %s\n", target);
            else
                printf("AT-SPI %s: %s\n", click ? "activated" : "found", target);
            return ok;
        }
        g_usleep(150000);
    }
    fprintf(stderr, "FAIL: missing %s, GTK application registered = %d\n", target, found_app);
    return FALSE;
}

int main(int argc, char **argv) {
    if (argc != 2 || g_strcmp0(g_getenv("KAY_TEST_PRIVATE_BUS"), "1"))
        return 2;
    guint64 pid = g_ascii_strtoull(argv[1], NULL, 10);
    if (pid < 2 || pid > G_MAXUINT || atspi_init() != 0)
        return 2;
    atspi_set_timeout(1500, 3000);
    AtspiAccessible *desktop = atspi_get_desktop(0);
    const char *views[][2] = {
        {"Personal Lexicon", "Filter Personal Lexicon"},
        {"System Doctor", "Dictation checks"},
        {"Conductor", "Active Conductor Confirm Gate"},
        {"History & Settings", "Local dictation history"},
        // Model setup also appears in Settings. This region is Home-only.
        {"Dictate", "Listening view"},
    };
    gboolean ok = desktop && check(desktop, pid, "Offline speech model", FALSE);
    for (guint i = 0; ok && i < G_N_ELEMENTS(views); i++)
        ok = check(desktop, pid, views[i][0], TRUE) && check(desktop, pid, views[i][1], FALSE);
    g_clear_object(&desktop);
    atspi_exit();
    return ok ? 0 : 1;
}
