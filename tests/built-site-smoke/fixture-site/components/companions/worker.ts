import { extra } from "./worker-dep";
self.onmessage = (event: MessageEvent<number>) => self.postMessage(event.data + extra);
