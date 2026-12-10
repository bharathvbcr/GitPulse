<script lang="ts">
  import PermissionsSettings from "../PermissionsSettings.svelte";
  import AwakeSettings from "../AwakeSettings.svelte";

  let {
    active = false,
    shown,
    filtering = false,
  }: {
    active?: boolean;
    shown: (id: string) => boolean;
    filtering?: boolean;
  } = $props();
</script>

<div class="flex flex-col gap-4">
  <PermissionsSettings {active} {shown} {filtering} />
  <AwakeSettings {shown} {filtering} {active} />
</div>
