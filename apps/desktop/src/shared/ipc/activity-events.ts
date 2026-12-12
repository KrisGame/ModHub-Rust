import { listen } from "@tauri-apps/api/event";
import type { UnlistenFn } from "@tauri-apps/api/event";

type Receiver = (payload: unknown) => void;
interface Channel {
  receivers: Set<Receiver>;
  ready: Promise<UnlistenFn>;
}
const channels = new Map<string, Channel>();

export async function listenActivityEvent(
  name: string,
  receive: Receiver,
): Promise<UnlistenFn> {
  let channel = channels.get(name);
  if (!channel) {
    const receivers = new Set<Receiver>([receive]);
    channel = {
      receivers,
      ready: listen<unknown>(
        name,
        ({ payload }) => {
          for (const receiver of receivers) receiver(payload);
        },
        { target: { kind: "WebviewWindow", label: "main" } },
      ),
    };
    channels.set(name, channel);
  }
  const { receivers, ready } = channel;
  receivers.add(receive);
  try {
    const off = await ready;
    return () => {
      if (receivers.delete(receive) && receivers.size === 0) {
        channels.delete(name);
        off();
      }
    };
  } catch (error) {
    if (channels.get(name) === channel) channels.delete(name);
    throw error;
  }
}
