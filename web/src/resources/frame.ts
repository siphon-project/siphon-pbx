// What a schedule, queue or prompt form is shown in: a panel beside its page's list (EditorPanel), a
// dialog (Modal), or the drawer over the flow editor's inspector (Drawer). The form brings its title,
// fields and actions; the frame lays them out.

import type { ComponentType, ReactNode } from "react";

export type Frame = ComponentType<{
  title: string;
  onClose: () => void;
  children: ReactNode;
  footer?: ReactNode;
}>;
