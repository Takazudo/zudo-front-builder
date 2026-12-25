import { Island } from "@takazudo/zfb";

import { CompanionProbe } from "../components/companion-probe";

export default function CompanionsPage() {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>built-site-smoke companions</title>
      </head>
      <body>
        <Island when="load">
          <CompanionProbe />
        </Island>
      </body>
    </html>
  );
}
