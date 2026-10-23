// Command geoip writes the two MaxMind-format databases the geo tests read: a country database and an
// ASN database that place the three RFC 5737 documentation networks, and nothing else.
//
//	192.0.2.0/24     NL  AS64496
//	198.51.100.0/24  DE  AS64497
//	203.0.113.0/24   RU  AS64511
//
// Loopback and every other address stay unmapped, so a reader answers them as an address it cannot place.
// The autonomous system numbers are from the documentation range (RFC 5398).
//
// The writer is MaxMind's own (github.com/maxmind/mmdbwriter), so the reader siphon-pbx uses is tested
// against files a third party wrote. Run it as the README says; nothing builds it otherwise.
package main

import (
	"log"
	"net"
	"os"

	"github.com/maxmind/mmdbwriter"
	"github.com/maxmind/mmdbwriter/mmdbtype"
)

// buildEpoch is fixed, so the same generator writes the same bytes.
const buildEpoch = 1792800000

type network struct {
	cidr    string
	country string
	asn     uint32
}

var networks = []network{
	{"192.0.2.0/24", "NL", 64496},
	{"198.51.100.0/24", "DE", 64497},
	{"203.0.113.0/24", "RU", 64511},
}

func newTree(databaseType string) *mmdbwriter.Tree {
	tree, err := mmdbwriter.New(mmdbwriter.Options{
		BuildEpoch:   buildEpoch,
		DatabaseType: databaseType,
		Description:  map[string]string{"en": "siphon-pbx test fixture: RFC 5737 networks only"},
		// The documentation networks are reserved, and the writer refuses to place a reserved network
		// unless told to.
		IncludeReservedNetworks: true,
		IPVersion:               6,
		RecordSize:              24,
	})
	if err != nil {
		log.Fatal(err)
	}
	return tree
}

func insert(tree *mmdbwriter.Tree, cidr string, value mmdbtype.DataType) {
	_, parsed, err := net.ParseCIDR(cidr)
	if err != nil {
		log.Fatal(err)
	}
	if err := tree.Insert(parsed, value); err != nil {
		log.Fatal(err)
	}
}

func write(tree *mmdbwriter.Tree, path string) {
	file, err := os.Create(path)
	if err != nil {
		log.Fatal(err)
	}
	if _, err := tree.WriteTo(file); err != nil {
		log.Fatal(err)
	}
	if err := file.Close(); err != nil {
		log.Fatal(err)
	}
}

func main() {
	country := newTree("GeoLite2-Country")
	asn := newTree("GeoLite2-ASN")
	for _, entry := range networks {
		place := mmdbtype.Map{"iso_code": mmdbtype.String(entry.country)}
		insert(country, entry.cidr, mmdbtype.Map{
			"country":            place,
			"registered_country": place,
		})
		insert(asn, entry.cidr, mmdbtype.Map{
			"autonomous_system_number":       mmdbtype.Uint32(entry.asn),
			"autonomous_system_organization": mmdbtype.String("Documentation network"),
		})
	}
	write(country, "GeoLite2-Country.mmdb")
	write(asn, "GeoLite2-ASN.mmdb")
}
