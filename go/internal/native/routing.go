package native

type Partition struct {
	ID           uint64
	Parent       *uint64
	Depth        uint32
	Rows, Blocks uint64
}

type Routing struct {
	Generation uint64
	Version    uint8
	Partitions []Partition
}

type PartitionLocation struct {
	Generation, Partition uint64
}

func ReadRouting(check func() error, id DatabaseID, key *Key) (Routing, PartitionLocation, error) {
	action := "routing"
	if key != nil {
		action = "locate"
	}
	req := struct {
		Op     string     `json:"op"`
		Action string     `json:"action"`
		ID     DatabaseID `json:"id"`
		Key    *Key       `json:"key,omitempty"`
	}{"database_v1", action, id, key}
	var reply struct {
		Routing
		Partition *uint64
		Failure   string
	}
	if _, err := DatabaseCallUntil(check, req, &reply, nil); err != nil {
		return Routing{}, PartitionLocation{}, err
	}
	if err := check(); err != nil {
		return Routing{}, PartitionLocation{}, err
	}
	if reply.Failure == "ambiguous" {
		return Routing{}, PartitionLocation{}, ErrAmbiguous
	}
	if reply.Generation == 0 || (key == nil && len(reply.Partitions) < 32) || reply.Failure != "" {
		return Routing{}, PartitionLocation{}, ErrInvalid
	}
	if key != nil {
		if reply.Partition == nil {
			return Routing{}, PartitionLocation{}, ErrInvalid
		}
		return Routing{}, PartitionLocation{reply.Generation, *reply.Partition}, nil
	}
	return reply.Routing, PartitionLocation{}, nil
}
