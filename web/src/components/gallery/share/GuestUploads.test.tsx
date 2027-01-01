import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "../../../api/gallery";
import { GuestUploads } from "./GuestUploads";

vi.mock("../../../api/gallery", async (original) => ({
  ...(await original<typeof import("../../../api/gallery")>()),
  listGuestUploads: vi.fn(),
  decideGuestUploads: vi.fn(),
}));
const { listGuestUploads, decideGuestUploads } = vi.mocked(api);

const upload = (id: string, guest: string | null) => ({ id, token: "T", guest, title: "Trip", albumId: "alb_1", preview: `/v1/media/share-uploads/${id}/preview`, width: 4, height: 3, createdAt: "2027-01-01T10:00:00Z" });

beforeEach(() => {
  vi.clearAllMocks();
  listGuestUploads.mockResolvedValue([upload("u1", "Anna"), upload("u2", null)]);
  decideGuestUploads.mockImplementation(async (d) => ({ decided: [...(d.approve ?? []), ...(d.reject ?? [])], failed: 0 }));
});

describe("pictures waiting for approval", () => {
  it("draws nothing while none wait", async () => {
    listGuestUploads.mockResolvedValue([]);
    const { container } = render(() => <GuestUploads />);
    await waitFor(() => expect(listGuestUploads).toHaveBeenCalled());
    expect(container.querySelector("section")).toBeNull();
  });

  it("names who sent each picture and approves one", async () => {
    const onApproved = vi.fn();
    render(() => <GuestUploads onApproved={onApproved} />);
    expect(await screen.findByRole("heading", { name: "Waiting for your approval · 2" })).toBeInTheDocument();
    expect(screen.getByText("Guest")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /^Approve: Anna/ }));
    await waitFor(() => expect(decideGuestUploads).toHaveBeenCalledWith({ approve: ["u1"] }));
    await waitFor(() => expect(screen.getAllByRole("listitem")).toHaveLength(1));
    expect(screen.getByRole("status")).toHaveTextContent("1 picture is in the album now.");
    expect(onApproved).toHaveBeenCalledTimes(1);
  });

  it("goes from picture to picture in the large view", async () => {
    render(() => <GuestUploads />);
    fireEvent.click(await screen.findByRole("button", { name: /^Open the picture: Anna/ }));
    const view = screen.getByRole("dialog");
    expect(view).toHaveTextContent("Anna Trip");
    fireEvent.click(within(view).getByRole("button", { name: /^Reject: Anna/ }));
    await waitFor(() => expect(decideGuestUploads).toHaveBeenCalledWith({ reject: ["u1"] }));
    await waitFor(() => expect(screen.getByRole("dialog")).toHaveTextContent("Guest Trip"));
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: /^Approve: Guest/ }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(decideGuestUploads).toHaveBeenLastCalledWith({ approve: ["u2"] });
  });

  it("asks before it deletes all of them", async () => {
    const onApproved = vi.fn();
    render(() => <GuestUploads onApproved={onApproved} />);
    fireEvent.click(await screen.findByRole("button", { name: "Reject all" }));
    expect(decideGuestUploads).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Delete them" }));
    await waitFor(() => expect(decideGuestUploads).toHaveBeenCalledWith({ reject: ["u1", "u2"] }));
    await waitFor(() => expect(screen.queryByRole("listitem")).toBeNull());
    expect(onApproved).not.toHaveBeenCalled();
  });

  it("keeps a picture and says so when the server refuses", async () => {
    decideGuestUploads.mockRejectedValueOnce(new Error("down"));
    render(() => <GuestUploads />);
    fireEvent.click(await screen.findByRole("button", { name: /^Reject: Anna/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent("That didn't work");
    const anna = screen.getAllByRole("listitem")[0]!;
    expect(within(anna).getByRole("button", { name: /^Reject/ })).toBeEnabled();
  });
});
