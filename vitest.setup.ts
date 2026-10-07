// RTL only auto-registers cleanup when a global afterEach exists; vitest
// runs without globals here, so the hook is wired explicitly once.
import { cleanup } from "@testing-library/react";
import { afterEach } from "vitest";

afterEach(cleanup);
