import { useEffect, useState } from "react";
import { Stack } from "expo-router";
import { StatusBar } from "expo-status-bar";
import { SafeAreaProvider } from "react-native-safe-area-context";
import { WaylodeCrypto } from "@waylode/crypto";
import type { PairedRelayHost } from "@/client/noiseRelayTransport";
import { ControlPlaneProvider } from "@/state/ControlPlaneContext";
import { colors } from "@/theme/tokens";

export default function RootLayout() {
  const [pairedHost, setPairedHost] = useState<PairedRelayHost | null>(null);

  useEffect(() => {
    let active = true;
    WaylodeCrypto.loadPairedHost()
      .then((persisted) => {
        if (active && persisted?.remoteCertJson) {
          setPairedHost(persisted);
        }
      })
      .catch(() => {
        // Native module unavailable in preview/non-dev-client environments.
      });
    return () => {
      active = false;
    };
  }, []);

  return (
    <SafeAreaProvider>
      <ControlPlaneProvider pairedHost={pairedHost}>
        <StatusBar style="light" />
        <Stack
          screenOptions={{
            headerStyle: { backgroundColor: colors.surface },
            headerTintColor: colors.text,
            headerTitleStyle: { fontWeight: "700" },
            contentStyle: { backgroundColor: colors.bg },
          }}
        >
          <Stack.Screen name="index" options={{ title: "Waylode Control Plane" }} />
          <Stack.Screen
            name="approvals/[ticketId]"
            options={{ title: "Approval Request", presentation: "modal" }}
          />
          <Stack.Screen name="sessions/[key]" options={{ title: "Session Detail" }} />
          <Stack.Screen name="pair" options={{ title: "QR Pairing & Devices" }} />
          <Stack.Screen
            name="pty/[sessionKey]"
            options={{ title: "PTY Drawer (Read-Only)", presentation: "modal" }}
          />
        </Stack>
      </ControlPlaneProvider>
    </SafeAreaProvider>
  );
}
