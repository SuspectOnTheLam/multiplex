import { SettingsSection } from "@bb/shared-ui/settings-section";
import { PluginProjectSettingsForm } from "@/components/plugin/PluginSettings";
import { PluginProjectSettingsSections } from "@/components/plugin/PluginSettingsSections";
import { usePluginList } from "@/hooks/queries/plugin-settings-queries";
import { usePluginSlotKind } from "@/lib/plugin-slots";

const PLUGIN_PROJECT_SETTINGS_DESCRIPTION =
  "Settings that plugins keep for this project. A value set here applies to this project only; the rest follow each plugin's own settings.";

export function PluginProjectSettings({ projectId }: { projectId: string }) {
  const pluginList = usePluginList({ enabled: true });
  const settingsSections = usePluginSlotKind("settingsSections");
  const plugins = pluginList.data?.plugins ?? [];
  const withFields = new Set(
    plugins
      .filter(
        (plugin) =>
          plugin.enabled &&
          plugin.status === "running" &&
          plugin.hasProjectSettings,
      )
      .map((plugin) => plugin.id),
  );
  const withSections = new Set(
    settingsSections
      .filter((section) => section.experimental_page === "project")
      .map((section) => section.pluginId),
  );
  const pluginIds = [...new Set([...withFields, ...withSections])].sort();
  if (pluginIds.length === 0) return null;
  const names = new Map(
    plugins.map((plugin) => [plugin.id, plugin.name ?? plugin.id] as const),
  );
  return (
    <SettingsSection
      title="Plugins"
      description={PLUGIN_PROJECT_SETTINGS_DESCRIPTION}
    >
      <div className="space-y-6" data-testid="plugin-project-settings">
        {pluginIds.map((pluginId) => (
          <section
            key={pluginId}
            className="space-y-3"
            aria-label={names.get(pluginId) ?? pluginId}
          >
            <h3 className="text-xs font-medium text-foreground">
              {names.get(pluginId) ?? pluginId}
            </h3>
            {withFields.has(pluginId) ? (
              <PluginProjectSettingsForm
                pluginId={pluginId}
                projectId={projectId}
              />
            ) : null}
            <PluginProjectSettingsSections
              pluginId={pluginId}
              projectId={projectId}
            />
          </section>
        ))}
      </div>
    </SettingsSection>
  );
}
